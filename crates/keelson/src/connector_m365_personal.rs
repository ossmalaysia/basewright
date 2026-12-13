//! Delegated Microsoft sending credentials, one per signed-in portal user.
use super::{refresh_words, unreachable_words, GErr, Poll, Target};
use crate::remote_access;
use keelson_core::connectors::sending::{self, SendOutcome};
use keelson_core::{iso, new_id, path_encode, unix_millis, ApiErr, App};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SCOPES: &str = "offline_access User.Read Mail.Send";
const HOUR: u64 = 3_600_000;
const RETRY: u64 = 300_000;

type Refusal = keelson_core::remote_access::Refusal;

fn storage_error(_: String) -> Refusal {
    (
        500,
        "send_account_storage",
        "The personal sending connection could not be read or saved".into(),
    )
}

fn has_send_scope(scopes: &str) -> bool {
    scopes.split_whitespace().any(|scope| {
        scope
            .trim_start_matches("https://graph.microsoft.com/")
            .eq_ignore_ascii_case("Mail.Send")
    })
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().filter(|s| !s.is_empty())
}

pub(crate) fn account_id(user: &str) -> String {
    format!("{:x}", Sha256::digest(user.as_bytes()))
}

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) struct Account {
    pub id: String,
    value: Value,
}

impl Account {
    pub fn owner(&self) -> &str {
        self.value["user_id"].as_str().unwrap()
    }
    pub fn address(&self) -> &str {
        self.value["address"].as_str().unwrap()
    }
    fn outage(&self) -> Option<&str> {
        text(&self.value, "outage")
    }
    fn recovering(&self) -> bool {
        self.value["recovering"] == true
    }
    pub fn needs_sign_in(&self) -> bool {
        text(&self.value, "refresh_token").is_none()
            || (self.outage().is_some() && !self.recovering())
    }

    pub fn view(&self, app: &App) -> Value {
        json!({
            "id": self.id, "address": self.address(), "connected_by": self.owner(),
            "needs_sign_in": self.needs_sign_in(),
            "status": if self.needs_sign_in() { "sign_in_again" } else { "ready" },
            "last_sent": sending::last_sent(&app.db, None, Some(&self.id), Some(self.address())),
        })
    }
}

struct Cached {
    refresh: String,
    access: String,
    until: Instant,
}

#[derive(Clone)]
struct Pending {
    code: super::DeviceCode,
    expires_at: u64,
    next_poll: u64,
}

impl Pending {
    fn view(&self) -> Value {
        json!({"state": "waiting", "verification_uri": self.code.verification_uri,
            "user_code": self.code.user_code, "expires_at": iso(self.expires_at)})
    }
}

pub(crate) struct PersonalSending {
    dir: PathBuf,
    target: Target,
    auth: ureq::Agent,
    tokens: Mutex<HashMap<String, Cached>>,
    pending: Mutex<HashMap<String, Pending>>,
    checks: Mutex<HashMap<String, u64>>,
}

impl PersonalSending {
    pub fn new(data: &Path) -> Self {
        let target = super::target_of(&json!({
            "signin_client_id": std::env::var("KEELSON_SEND_CLIENT_ID").ok(),
            "signin_tenant": std::env::var("KEELSON_SEND_TENANT").ok(),
        }))
        .expect("the built-in Microsoft client id is configured");
        Self::with_target(data, target)
    }

    pub fn with_target(data: &Path, target: Target) -> Self {
        Self {
            dir: data.join("connectors"),
            target,
            auth: ureq::AgentBuilder::new()
                .redirects(0)
                .max_idle_connections(0)
                .timeout_connect(Duration::from_secs(5))
                .timeout(Duration::from_secs(15))
                .build(),
            tokens: Mutex::default(),
            pending: Mutex::default(),
            checks: Mutex::default(),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("send-account-{id}.token.json"))
    }

    fn lock_file(&self, name: &str) -> Result<File, Refusal> {
        remote_access::ensure_dir(&self.dir).map_err(storage_error)?;
        let file = remote_access::file_lock(&self.dir.join(name), false).map_err(storage_error)?;
        #[cfg(not(unix))]
        file.lock().map_err(|e| storage_error(e.to_string()))?;
        Ok(file)
    }

    fn lock(&self, id: &str) -> Result<File, Refusal> {
        if !valid_id(id) {
            return Err((
                404,
                "send_account_not_found",
                "There is no such personal sending connection".into(),
            ));
        }
        self.lock_file(&format!("send-account-{id}.lock"))
    }

    pub fn read(&self, id: &str) -> Result<Option<Account>, Refusal> {
        if !valid_id(id) {
            return Err((
                404,
                "send_account_not_found",
                "There is no such personal sending connection".into(),
            ));
        }
        let Some(value) = super::read_private(&self.path(id), id, "personal sending sign-in")
            .map_err(storage_error)?
        else {
            return Ok(None);
        };
        if !text(&value, "user_id").is_some_and(|user| account_id(user) == id)
            || !text(&value, "address").is_some_and(super::send::address_ok)
        {
            return Err(storage_error("invalid sending credentials".into()));
        }
        Ok(Some(Account {
            id: id.into(),
            value,
        }))
    }

    fn save(&self, account: &Account) -> Result<(), Refusal> {
        remote_access::write_private(&self.path(&account.id), &account.value.to_string())
            .map_err(storage_error)
    }

    pub fn accounts(&self) -> Result<Vec<Account>, Refusal> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(storage_error(e.to_string())),
        };
        let mut accounts = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| storage_error(e.to_string()))?;
            let file = entry.file_name();
            let Some(id) = file
                .to_str()
                .and_then(|name| name.strip_prefix("send-account-"))
                .and_then(|name| name.strip_suffix(".token.json"))
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            if let Some(account) = self.read(id)? {
                accounts.push(account);
            }
        }
        accounts.sort_by(|a, b| a.address().cmp(b.address()));
        Ok(accounts)
    }

    pub fn begin(&self, user: &str) -> Result<Value, Refusal> {
        let id = account_id(user);
        let _lock = self.lock(&id)?;
        let now = unix_millis();
        if let Some(flow) = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .filter(|flow| flow.expires_at > now)
        {
            return Ok(flow.view());
        }
        let code = super::device_start(&self.auth, &self.target, SCOPES)
            .map_err(|e| (502, "signin_failed", e))?;
        let flow = Pending {
            expires_at: now.saturating_add(code.expires_in.saturating_mul(1000)),
            next_poll: now.saturating_add(code.interval.saturating_mul(1000)),
            code,
        };
        let result = flow.view();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, flow| flow.expires_at > now);
        pending.insert(id, flow);
        Ok(result)
    }

    pub fn poll(&self, user: &str) -> Result<Value, Refusal> {
        let id = account_id(user);
        let _lock = self.lock(&id)?;
        let now = unix_millis();
        let flow = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned();
        let Some(mut flow) = flow else {
            return Ok(
                json!({"state": if self.read(&id)?.is_some() { "connected" } else { "disconnected" }}),
            );
        };
        if flow.expires_at <= now {
            self.clear_pending(&id);
            return Ok(json!({"state": "expired"}));
        }
        if flow.next_poll > now {
            return Ok(flow.view());
        }
        match super::device_poll(&self.auth, &self.target, &flow.code.device_code) {
            poll @ (Poll::Pending | Poll::SlowDown) => {
                if poll == Poll::SlowDown {
                    flow.code.interval = flow.code.interval.saturating_add(5);
                }
                flow.next_poll =
                    unix_millis().saturating_add(flow.code.interval.max(1).saturating_mul(1000));
                let result = flow.view();
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, flow);
                Ok(result)
            }
            result => {
                self.clear_pending(&id);
                match result {
                    Poll::Done {
                        access_token,
                        refresh_token,
                        scopes,
                    } => {
                        if !has_send_scope(&scopes) {
                            return Err((
                                409,
                                "signin_failed",
                                "Microsoft did not grant the Mail.Send permission".into(),
                            ));
                        }
                        let address = self.identity(&access_token)?;
                        self.bind(&id, user, &address, &refresh_token)?;
                        Ok(json!({"state": "connected", "address": address}))
                    }
                    Poll::Declined => Ok(json!({"state": "refused"})),
                    Poll::Expired => Ok(json!({"state": "expired"})),
                    Poll::Failed(message) => Err((502, "signin_failed", message)),
                    Poll::Pending | Poll::SlowDown => unreachable!(),
                }
            }
        }
    }

    fn identity(&self, token: &str) -> Result<String, Refusal> {
        let refused = || {
            (
                502,
                "signin_failed",
                "Microsoft did not return an email address for the signed-in account".into(),
            )
        };
        let response = self
            .auth
            .get(&format!(
                "{}/me?$select=mail,userPrincipalName",
                self.target.graph
            ))
            .set("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(|_| refused())?;
        let body = super::read_body(response).map_err(|_| refused())?;
        let me: Value = serde_json::from_slice(&body).map_err(|_| refused())?;
        let address = ["mail", "userPrincipalName"]
            .into_iter()
            .filter_map(|key| text(&me, key))
            .map(str::trim)
            .find(|address| super::send::address_ok(address))
            .ok_or_else(refused)?;
        Ok(address.to_ascii_lowercase())
    }

    // The caller holds the account lock. Serialize address claims across
    // accounts as well, so one verified address can never have two routes.
    fn bind(&self, id: &str, user: &str, address: &str, refresh: &str) -> Result<(), Refusal> {
        let _bindings = self.lock_file("send-accounts.lock")?;
        if self
            .accounts()?
            .iter()
            .any(|a| a.id != id && a.address().eq_ignore_ascii_case(address))
        {
            return Err((
                409,
                "send_address_connected",
                "That Microsoft address already has a personal sending connection".into(),
            ));
        }
        let old = self
            .read(id)?
            .filter(|a| a.address().eq_ignore_ascii_case(address));
        let outage = old.as_ref().and_then(Account::outage);
        self.save(&Account {
            id: id.into(),
            value: json!({
                "user_id": user, "address": address, "refresh_token": refresh,
                "outage": outage, "recovering": outage.is_some(),
            }),
        })?;
        self.clear_token(id);
        self.checks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        Ok(())
    }

    pub fn disconnect(&self, id: &str) -> Result<(), Refusal> {
        let _lock = self.lock(id)?;
        match fs::remove_file(self.path(id)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(storage_error(e.to_string())),
        }
        self.clear_pending(id);
        self.clear_token(id);
        self.checks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        Ok(())
    }

    fn clear_pending(&self, id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    fn clear_token(&self, id: &str) {
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    fn token(&self, account: &mut Account, force: bool) -> Result<String, GErr> {
        let refresh = text(&account.value, "refresh_token").ok_or(GErr::NotConnected)?;
        if !force {
            if let Some(token) = self
                .tokens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&account.id)
                .filter(|token| token.refresh == refresh && Instant::now() < token.until)
            {
                return Ok(token.access.clone());
            }
        }
        let url = format!(
            "{}/{}/oauth2/v2.0/token",
            self.target.login,
            path_encode(&self.target.tenant)
        );
        let answer = super::refresh_request(
            &self.auth,
            &url,
            &self.target.client_id,
            refresh,
            SCOPES,
            None,
        );
        // Callers hold this account's file lock across the refresh and save.
        // Also compare the original credentials before using the answer.
        let current = self.read(&account.id).map_err(|e| GErr::SignIn(e.2))?;
        if current.as_ref().map(|a| &a.value) != Some(&account.value) {
            return Err(GErr::SignIn(
                "the saved sign-in changed during the refresh".into(),
            ));
        }
        let answer = answer.map_err(|answer| match answer {
            Value::String(why) => GErr::SignIn(unreachable_words(&why)),
            answer => GErr::Reconnect(refresh_words(&answer)),
        })?;
        if let Some(rotated) = text(&answer, "refresh_token") {
            if rotated != refresh {
                account.value["refresh_token"] = json!(rotated);
                self.save(account).map_err(|e| GErr::SignIn(e.2))?;
            }
        }
        if answer["scope"]
            .as_str()
            .is_some_and(|scope| !has_send_scope(scope))
        {
            return Err(GErr::Reconnect(
                "Microsoft did not grant the Mail.Send permission".into(),
            ));
        }
        let (access, until) = super::access_token(&answer)
            .ok_or_else(|| GErr::SignIn("the sign-in service gave no token".into()))?;
        let token = Cached {
            access: access.clone(),
            until,
            refresh: account.value["refresh_token"].as_str().unwrap().into(),
        };
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account.id.clone(), token);
        Ok(access)
    }

    fn mark_lapsed(&self, account: &mut Account) -> Result<(), Refusal> {
        self.clear_token(&account.id);
        if account.outage().is_none() || account.recovering() {
            account.value["outage"] = json!(new_id());
            account.value["recovering"] = json!(false);
            self.save(account)?;
        }
        Ok(())
    }

    pub fn send(
        &self,
        id: &str,
        address: &str,
        post: impl FnOnce(&str, &str, &str, &str) -> SendOutcome,
    ) -> Result<SendOutcome, GErr> {
        let _lock = self.lock(id).map_err(|e| GErr::SignIn(e.2))?;
        let mut account = self
            .read(id)
            .map_err(|e| GErr::SignIn(e.2))?
            .filter(|a| a.address().eq_ignore_ascii_case(address))
            .ok_or(GErr::NotConnected)?;
        let refresh = text(&account.value, "refresh_token")
            .unwrap_or_default()
            .to_owned();
        let token = if account.needs_sign_in() {
            Err(GErr::NotConnected)
        } else {
            self.token(&mut account, false)
        };
        let token = match token {
            Err(error @ (GErr::Reconnect(_) | GErr::NotConnected)) => {
                self.mark_lapsed(&mut account)
                    .map_err(|e| GErr::SignIn(e.2))?;
                return Err(error);
            }
            result => result?,
        };
        let url = format!("{}/me/sendMail", self.target.graph);
        let outcome = post(
            &url,
            &token,
            &refresh,
            account.value["refresh_token"].as_str().unwrap(),
        );
        if matches!(&outcome, SendOutcome::Failed { error, .. } if error == super::send::RECONNECT)
        {
            // Keep the provider outcome even if status storage fails. The
            // queue must never retry a send on account of a status write.
            let _ = self.mark_lapsed(&mut account);
        }
        Ok(outcome)
    }

    pub fn tick(&self, app: &App, now: u64) -> Result<(), ApiErr> {
        let api_error = |e: Refusal| (e.0, e.1, e.2, None);
        let mut error = None;
        for account in self.accounts().map_err(api_error)? {
            if let Err(e) = self.check(app, &account.id, now, api_error) {
                error.get_or_insert(e);
            }
        }
        error.map_or(Ok(()), Err)
    }

    fn check(
        &self,
        app: &App,
        id: &str,
        now: u64,
        api_error: impl Fn(Refusal) -> ApiErr,
    ) -> Result<(), ApiErr> {
        let _lock = self.lock(id).map_err(&api_error)?;
        let Some(mut account) = self.read(id).map_err(&api_error)? else {
            return Ok(());
        };
        let due = self
            .checks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied()
            .unwrap_or(0);
        if due <= now {
            let delay = match self.token(&mut account, true) {
                Ok(_) => {
                    if account.outage().is_some() && !account.recovering() {
                        account.value["recovering"] = json!(true);
                        self.save(&account).map_err(&api_error)?;
                    }
                    HOUR
                }
                Err(GErr::Reconnect(_) | GErr::NotConnected) => {
                    self.mark_lapsed(&mut account).map_err(&api_error)?;
                    HOUR
                }
                Err(_) if account.recovering() => return Ok(()),
                Err(_) => RETRY,
            };
            self.checks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.into(), now.saturating_add(delay));
        }
        if let Some(outage) = account.outage() {
            let recovering = account.recovering();
            sending::personal_connection_notice(
                app,
                account.owner(),
                account.address(),
                outage,
                recovering,
            )?;
            if recovering {
                for (entity, def) in app.contract["entities"].as_object().into_iter().flatten() {
                    if sending::connector_of(def) == Some(super::NAME) {
                        sending::resend_personal(app, entity, now as i64, id, account.address())?;
                    }
                }
                account.value["outage"] = Value::Null;
                account.value["recovering"] = json!(false);
                self.save(&account).map_err(api_error)?;
            }
        }
        Ok(())
    }
}
