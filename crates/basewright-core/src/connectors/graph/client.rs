//! The client: tokens, requests to Graph, and the reading of mailboxes, a page
//! at a time.
use super::*;
use std::sync::Mutex;

/// Where one page left off (its changes went to the sink).
pub struct Page {
    /// The position to save once every change is kept.
    pub position: BTreeMap<String, String>,
    /// More changes are waiting: ask again.
    pub more: bool,
}

pub struct Client<H, S> {
    pub http: H,
    pub store: S,
    /// Access tokens by entity and credentials, until shortly before they
    /// expire (Unix milliseconds).
    tokens: Mutex<HashMap<String, (String, u64)>>,
    /// One refresh at a time, so two never race to save a rotated token.
    refreshing: Turn,
    /// Serialize token writes, allowing a new sign-in while a refresh is in flight.
    sign_in_write: Mutex<()>,
    /// The ids of the Inbox, Sent Items and Deleted Items, per mailbox.
    folder_ids: Mutex<HashMap<String, [String; 3]>>,
    /// The longest wait for one Retry-After.
    pub max_wait: Duration,
    /// How many times a throttled request is sent in all.
    pub tries: u32,
    /// How much longer to wait between polls after `slow_down` (5 s; tests less).
    pub slow_down_step: Duration,
    /// Mails in one page (a page is what a host does between two saved positions).
    pub page: usize,
    /// A larger attachment is only named; so is one that would take a mail's
    /// attachments past `mail_max` in all (bytes).
    pub attachment_max: u64,
    pub mail_max: u64,
}

/// What an admin does when Microsoft refuses the app a mailbox. The permission is given in Exchange,
/// for chosen mailboxes; consent in Entra would open every mailbox.
const APP_ACCESS: &str = "In Exchange Online, an admin must give the app the role Application Mail.Read for this mailbox. A change there can take up to 2 hours to work";

/// How far before the last complete read of a folder a fresh read starts, to
/// see mail that was moved or deleted around then.
const READ_AGAIN_MS: u64 = 7 * 24 * 60 * 60 * 1000;

impl<H: Http, S: Store> Client<H, S> {
    pub fn new(http: H, store: S) -> Self {
        Client {
            http,
            store,
            tokens: Mutex::default(),
            refreshing: Turn::default(),
            sign_in_write: Mutex::default(),
            folder_ids: Mutex::default(),
            max_wait: Duration::from_secs(60),
            tries: 4,
            slow_down_step: Duration::from_secs(5),
            page: PAGE,
            attachment_max: ATTACHMENT_MAX,
            mail_max: u64::MAX,
        }
    }

    pub fn settings(&self, entity: &str) -> Result<Settings, String> {
        Settings::parse(&self.store.raw(entity)?)
    }

    /// The addresses of the ordinary and shared mailboxes an entity reads.
    pub fn user_mailboxes(&self, entity: &str) -> Vec<String> {
        self.settings(entity).map(|s| s.mailboxes.into_iter().filter(|mb| mb.kind == Kind::User).map(|mb| mb.address).collect()).unwrap_or_default()
    }

    /// The saved sign-in (refresh token, scopes, account), if any.
    pub fn signed_in(&self, entity: &str) -> Result<Option<Value>, String> {
        self.store.signed_in(entity)
    }

    /// Saves a new sign-in and forgets the previous access tokens.
    pub fn save_sign_in(&self, entity: &str, v: &Value) -> Result<(), String> {
        let _one = self.sign_in_write.lock().unwrap_or_else(|e| e.into_inner());
        self.store.store_sign_in(entity, v)?;
        self.clear_tokens(entity);
        Ok(())
    }

    /// Forgets a sign-in and the access tokens made from it.
    pub fn forget_sign_in(&self, entity: &str) -> Result<(), String> {
        let _one = self.sign_in_write.lock().unwrap_or_else(|e| e.into_inner());
        self.clear_tokens(entity);
        self.store.remove_sign_in(entity)
    }

    /// Forgets the access tokens of an entity (a new sign-in was saved).
    fn clear_tokens(&self, entity: &str) {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| !k.starts_with(&format!("{}|", entity)));
    }

    pub fn token_key(entity: &str, s: &Settings) -> String {
        match &s.auth {
            Auth::App { tenant_id, client_id, .. } => format!("{}|app|{}|{}|{}", entity, s.login(), tenant_id, client_id),
            Auth::SignIn { tenant, client_id } => format!("{}|signin|{}|{}|{}", entity, s.login(), tenant, client_id),
        }
    }

    pub async fn token(&self, entity: &str, s: &Settings) -> Result<String, GErr> {
        self.token_for(entity, s, None).await
    }

    /// Refresh this saved sign-in even when its access token is still cached.
    pub async fn check_sign_in(&self, entity: &str, checked: &Value) -> Result<(), GErr> {
        let s = self.settings(entity).map_err(GErr::SignIn)?;
        if !matches!(s.auth, Auth::SignIn { .. }) { return Err(GErr::NotConnected); }
        self.token_for(entity, &s, Some(checked)).await.map(|_| ())
    }

    pub async fn token_for(&self, entity: &str, s: &Settings, checked: Option<&Value>) -> Result<String, GErr> {
        let key = Self::token_key(entity, s);
        let cached = || self.tokens.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
            .filter(|(_, until)| crate::unix_millis() < *until).map(|(t, _)| t.clone());
        if let Some(t) = checked.is_none().then(cached).flatten() { return Ok(t); }
        let _one = self.refreshing.take().await;
        if let Some(t) = checked.is_none().then(cached).flatten() { return Ok(t); }
        let v = match &s.auth {
            Auth::App { tenant_id, client_id, client_secret } => {
                let url = format!("{}/{}/oauth2/v2.0/token", s.login(), crate::path_encode(tenant_id));
                let form = [("client_id", client_id.as_str()), ("client_secret", client_secret.as_str()), ("scope", "https://graph.microsoft.com/.default"), ("grant_type", "client_credentials")];
                token_request(&self.http, &url, &form, None).await.map_err(|b| match b {
                    Value::String(why) => GErr::SignIn(unreachable_words(&why)),
                    b => GErr::SignIn(sign_in_words(&b)),
                })?
            }
            Auth::SignIn { tenant, client_id } => {
                let saved = self.signed_in(entity).map_err(|_| GErr::NotConnected)?.ok_or(GErr::NotConnected)?;
                let changed = || GErr::SignIn("the saved sign-in changed during the refresh".into());
                if checked.is_some_and(|t| t.get("connected_at") != saved.get("connected_at")) { return Err(changed()); }
                let refresh = saved.get("refresh_token").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).ok_or(GErr::NotConnected)?.to_string();
                let mut scopes = saved["scopes"].as_str().unwrap_or(BASE_SCOPES).to_string();
                if saved["tid"].is_null() && scope_allows_send(&saved)
                    && !scopes.split_whitespace().any(|s| s == "openid") {
                    scopes.push_str(" openid");
                }
                let url = format!("{}/{}/oauth2/v2.0/token", s.login(), crate::path_encode(tenant));
                let answer = refresh_request(&self.http, &url, client_id, &refresh, &scopes, None).await;
                let _write = self.sign_in_write.lock().unwrap_or_else(|e| e.into_inner());
                if self.signed_in(entity).map_err(GErr::SignIn)?.as_ref() != Some(&saved) { return Err(changed()); }
                let v = match answer {
                    Ok(v) => v,
                    Err(Value::String(why)) => return Err(GErr::SignIn(unreachable_words(&why))),
                    Err(body) => {
                        self.drop_token(entity, s);
                        return Err(GErr::Reconnect(refresh_words(&body)));
                    }
                };
                // the new refresh token is saved before its access token is used:
                // a crash between the two must never lose the only valid token
                let mut next = rotated_sign_in(&saved, &v);
                if saved["tid"].is_null() {
                    if let Some(tid) = response_tenant(&v) {
                        next["tid"] = json!(tid);
                    }
                }
                if next != saved {
                    self.store.store_sign_in(entity, &next).map_err(|_| GErr::SignIn("the new sign-in could not be saved".into()))?;
                }
                return self.cache_token(key, &v);
            }
        };
        self.cache_token(key, &v)
    }

    pub fn cache_token(&self, key: String, v: &Value) -> Result<String, GErr> {
        let (token, life) = access_token(v).ok_or_else(|| GErr::SignIn("the sign-in service gave no token".into()))?;
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).insert(key, (token.clone(), crate::unix_millis() + life.as_millis() as u64));
        Ok(token)
    }

    pub fn drop_token(&self, entity: &str, s: &Settings) {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).remove(&Self::token_key(entity, s));
    }

    /// A GET to Graph: with a token (a 401 gets a new one, once), both
    /// preferences, and waits on 429 and 503.
    pub async fn get(&self, entity: &str, s: &Settings, url: &str) -> Result<Value, GErr> {
        serde_json::from_slice(&self.get_bytes(entity, s, url).await?).map_err(|_| GErr::Status(200, "not JSON".into()))
    }

    /// The same GET, giving the body as it came (a file's bytes from `/$value`).
    pub async fn get_bytes(&self, entity: &str, s: &Settings, url: &str) -> Result<Vec<u8>, GErr> {
        let prefer = format!("{}{}", PREFER, self.page);
        let mut refreshed = false;
        let mut sent = 0;
        loop {
            let token = self.token(entity, s).await?;
            sent += 1;
            let bearer = format!("Bearer {}", token);
            let answer = self.http.get(url, &[("Authorization", &bearer), ("Prefer", &prefer)]).await.map_err(GErr::Network)?;
            match answer.status {
                0..=399 => return answer.body,
                401 if !refreshed => {
                    self.drop_token(entity, s);
                    refreshed = true;
                }
                429 | 503 => {
                    if sent >= self.tries {
                        return Err(GErr::Throttled);
                    }
                    let wait = answer.retry_after.unwrap_or_else(|| Duration::from_secs(1 << sent.min(5)));
                    self.http.sleep(wait.min(self.max_wait)).await;
                }
                c => {
                    let code = answer.body.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.pointer("/error/code").and_then(|c| c.as_str()).map(String::from)).unwrap_or_default();
                    return Err(GErr::Status(c, code.chars().filter(|c| c.is_ascii_alphanumeric()).take(80).collect()));
                }
            }
        }
    }

    /// The signed-in account: its name and address (`/me`).
    pub async fn account(&self, t: &Target, access_token: &str) -> Result<(String, String), String> {
        let bearer = format!("Bearer {}", access_token);
        let answer = self.http.get(&format!("{}/me?$select=displayName,mail,userPrincipalName", t.graph), &[("Authorization", &bearer)]).await
            .ok().filter(|a| a.status < 400).ok_or("signed in, but the account could not be read")?;
        let v: Value = answer.body.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let name = v.get("displayName").and_then(|n| n.as_str()).unwrap_or_default().to_string();
        let address = v.get("mail").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).or_else(|| v.get("userPrincipalName").and_then(|m| m.as_str())).unwrap_or_default().to_lowercase();
        Ok((name, address))
    }

    // ---- choosing mailboxes

    /// Which door a mailbox opens with: a user (ordinary or shared) mailbox,
    /// or a group. "Not allowed to look" is kept apart from "not found".
    pub async fn detect(&self, entity: &str, s: &Settings, address: &str) -> Result<Mailbox, Refused> {
        let address = address.trim().to_lowercase();
        if !crate::is_email(&address) {
            return Err(("invalid_address", format!("`{}` is not an email address", address)));
        }
        let stop = |e: GErr| ("unreachable", format!("{} could not be checked: {}", address, e.words()));
        let mut denied = false;
        match self.get(entity, s, &format!("{}/mailFolders/inbox?$select=id", s.user_path(&address))).await {
            Ok(_) => return Ok(Mailbox::new(address, Kind::User, None, false)),
            Err(GErr::Status(403, _)) => denied = true,
            Err(GErr::Status(400 | 404, _)) => {}
            Err(e) if e.stops_pull() => return Err(stop(e)),
            Err(_) => {}
        }
        let app = matches!(s.auth, Auth::App { .. });
        let needs_admin = || if app {
            ("denied", format!("{} is a Microsoft 365 group. The app needs the permissions GroupMember.Read.All and Group-Conversation.Read.All, approved by an admin in Microsoft Entra.", address))
        } else { ("needs_admin", format!("{} is a Microsoft 365 group. Reading a group's mail needs an administrator to sign in once and approve group access.", address)) };
        let filter = crate::path_encode(&format!("mail eq '{}'", address.replace('\'', "''")));
        let found = match self.get(entity, s, &format!("{}/groups?$select=id&$filter={}", s.graph(), filter)).await {
            Ok(v) => v.pointer("/value/0/id").and_then(|i| i.as_str()).map(String::from),
            // Resolving an address to a group needs a group permission. Without it we were not
            // allowed to look, so this may be a group (Microsoft answers 403 for a group's inbox
            // too) or a shared mailbox the account has no rights to: say both, and offer the
            // administrator's sign-in.
            Err(GErr::Status(403, _)) if app => {
                return Err(("denied", format!("The app may not open {}. {}. If it is a Microsoft 365 group, the app needs GroupMember.Read.All and Group-Conversation.Read.All in Microsoft Entra instead.", address, APP_ACCESS)))
            }
            Err(GErr::Status(403, _)) => {
                return Err(("needs_admin", format!("{} cannot be opened with this sign-in yet. If it is a Microsoft 365 group, an administrator must sign in once to approve reading group mail. If it is a shared mailbox, ask for Full Access to it in Exchange.", address)))
            }
            Err(e) if e.stops_pull() => return Err(stop(e)),
            Err(_) => None,
        };
        if let Some(id) = found {
            return match self.get(entity, s, &format!("{}/conversations?$top=1", s.group_path(&id))).await {
                Ok(_) => Ok(Mailbox::new(address, Kind::Group, Some(id), false)),
                Err(GErr::Status(403, _)) => Err(needs_admin()),
                Err(e) => Err(("unreadable", format!("{} is a group, but its conversations could not be read ({})", address, e.words()))),
            };
        }
        if denied && app {
            Err(("denied", format!("The app may not open {}. {}.", address, APP_ACCESS)))
        } else if denied {
            Err(("denied", format!("The signed-in account is not allowed to open {}. Ask for Full Access to it in Exchange, or sign in as an account that has it.", address)))
        } else {
            Err(("not_found", format!("No mailbox or group {} was found that the signed-in account can open. Check the address.", address)))
        }
    }

    /// The mailboxes the signed-in account may choose: its own first, then the
    /// Microsoft 365 groups it belongs to. Shared mailboxes cannot be listed
    /// by Microsoft Graph: they are typed.
    pub async fn choices(&self, entity: &str, s: &Settings) -> Result<Value, String> {
        let me = self.get(entity, s, &format!("{}/me?$select=displayName,mail,userPrincipalName", s.graph())).await.map_err(|e| e.words())?;
        let own = me.get("mail").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).or_else(|| me.get("userPrincipalName").and_then(|m| m.as_str())).unwrap_or_default().to_lowercase();
        let mut list = vec![json!({"address": own, "name": me.get("displayName").and_then(|n| n.as_str()).unwrap_or_default(), "kind": "user", "own": true})];
        let group_scopes = self.signed_in(entity).ok().flatten().and_then(|t| t.get("scopes").and_then(|x| x.as_str()).map(String::from)).map(|sc| sc.contains("Group-Conversation.Read.All")).unwrap_or(false);
        let mut groups_note = None;
        match self.get(entity, s, &format!("{}/me/memberOf?$select=id,displayName,mail,groupTypes&$top=100", s.graph())).await {
            Ok(v) => {
                for g in v.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
                    let unified = g.get("groupTypes").and_then(|t| t.as_array()).map(|t| t.iter().any(|x| x == "Unified")).unwrap_or(false);
                    let Some(mail) = g.get("mail").and_then(|m| m.as_str()).filter(|m| !m.is_empty()) else { continue };
                    if !unified {
                        continue;
                    }
                    list.push(json!({"address": mail.to_lowercase(), "name": g.get("displayName").and_then(|n| n.as_str()).unwrap_or_default(), "kind": "group", "group_id": g.get("id"), "needs_admin": !group_scopes}));
                }
            }
            Err(e) if e.stops_pull() => return Err(e.words()),
            Err(_) => groups_note = Some("Your groups could not be listed with this sign-in; type a group's address to check it."),
        }
        if list.len() == 1 && groups_note.is_none() && !group_scopes {
            groups_note = Some("Microsoft 365 groups are listed only after an administrator has signed in once. Until then, type a group's address to check it.");
        }
        Ok(json!({"account": {"name": me.get("displayName"), "address": own}, "choices": list, "groups_note": groups_note,
            "shared_hint": "Shared mailboxes cannot be listed by Microsoft; type the address."}))
    }

    // ---- reading a user mailbox

    /// The ids of the Inbox, Sent Items and Deleted Items, read once per mailbox.
    pub async fn folder_ids(&self, entity: &str, s: &Settings, mb: &Mailbox) -> Result<[String; 3], GErr> {
        let key = s.user_path(&mb.address);
        if let Some(ids) = self.folder_ids.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(ids.clone());
        }
        let mut ids = [String::new(), String::new(), String::new()];
        for (id, name) in ids.iter_mut().zip(["inbox", "sentitems", "deleteditems"]) {
            let v = self.get(entity, s, &format!("{}/mailFolders/{}?$select=id", key, name)).await?;
            *id = v.get("id").and_then(|i| i.as_str()).unwrap_or_default().to_string();
        }
        self.folder_ids.lock().unwrap_or_else(|e| e.into_inner()).insert(key, ids.clone());
        Ok(ids)
    }

    /// The change for one message seen in `folder`'s delta (`detailed`: `m`
    /// is already the whole message, read by its id). The facts always come
    /// from the message read by its id, never from the delta entry.
    /// `filed`: the message already made its record; its attachments never
    /// change once received or sent, so they are not read again and their
    /// facts are left out (the fields stay as they are).
    #[allow(clippy::too_many_arguments)]
    pub async fn message(&self, entity: &str, s: &Settings, mb: &Mailbox, folder: &str, m: &Value, detailed: bool, filed: Filed<'_>) -> Result<Change, GErr> {
        let raw = m.get("id").and_then(|i| i.as_str()).unwrap_or_default().to_string();
        let id = mb.pid(&raw);
        let m = if detailed {
            m.clone()
        } else {
            match self.get(entity, s, &self.by_id_url(s, mb, &raw)).await {
                Ok(v) => v,
                // gone since the page was made
                Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
                Err(e) => return Err(e),
            }
        };
        let mut facts = facts_of(folder, &m);
        facts.insert("mailbox".into(), json!(mb.address));
        facts.insert("mailboxes".into(), json!(mb.address));
        if filed.filed(&id) {
            return Ok(mb.upsert(id, facts, None));
        }
        let has_attachments = m["hasAttachments"].as_bool() == Some(true);
        self.mail_change(mb, id, facts, has_attachments.then(|| {
            let base = format!("{}/messages/{}/attachments", s.user_path(&mb.address), crate::path_encode(&raw));
            (entity, s, base, false)
        })).await
    }

    pub async fn mail_change(&self, mb: &Mailbox, id: String, mut facts: Map<String, Value>, attachments: Option<(&str, &Settings, String, bool)>) -> Result<Change, GErr> {
        let mut names = None;
        let mut attachment_error = None;
        if let Some((entity, settings, base, post)) = attachments {
            match self.attachments(entity, settings, &base, post, &mut names).await {
                Ok(files) => { facts.insert("attachments".into(), Value::Array(files)); }
                Err(e) if mb.known_only() && !e.stops_pull() => { attachment_error = Some(e.words()); }
                Err(e) => return Err(e),
            }
        } else {
            facts.insert("attachments".into(), Value::Null);
            names = Some(vec![]);
        }
        if let Some(names) = names {
            facts.insert("attachment_names".into(), if names.is_empty() { Value::Null } else { json!(names.join(", ")) });
        }
        Ok(mb.upsert(id, facts, attachment_error))
    }

    /// The file attachments kept (up to `attachment_max` each and `mail_max` in all, not inline), and the names of all.
    ///
    /// `post`: a group post's. Microsoft refuses a post's attachment as a
    /// resource (403) and serves its content at `/$value`, so
    /// its bytes are read there. A post's file that still cannot be read is
    /// named only: the mail is kept without it, since nothing a retry does
    /// would change the answer.
    pub async fn attachments(&self, entity: &str, s: &Settings, base: &str, post: bool, names: &mut Option<Vec<String>>) -> Result<Vec<Value>, GErr> {
        let name_of = |a: &Value| a.get("name").and_then(Value::as_str).unwrap_or("attachment").to_string();
        // A post's list is refused as a sub-resource (403) and served as an expansion of the
        // post, to the same caller.
        // The inner $select keeps the bytes out of the list.
        let list = if post {
            let post_url = base.trim_end_matches("/attachments");
            match self.get(entity, s, &format!("{}?$select=id&$expand=attachments($select=id,name,contentType,size,isInline)", post_url)).await {
                Ok(p) => json!({"value": p.get("attachments").cloned().unwrap_or(json!([]))}),
                Err(GErr::Status(403, _)) => {
                    *names = Some(vec![]);
                    return Ok(vec![]);
                }
                Err(e) => return Err(e),
            }
        } else {
            self.get(entity, s, &format!("{}?$select=id,name,contentType,size,isInline", base)).await?
        };
        let mut files = vec![];
        let mut kept = 0;
        let entries = list.get("value").and_then(Value::as_array).into_iter().flatten();
        *names = Some(entries.clone().map(name_of).collect());
        for a in entries {
            let name = name_of(a);
            let kind = a.get("@odata.type").and_then(|t| t.as_str()).unwrap_or("");
            let inline = a.get("isInline").and_then(|i| i.as_bool()) == Some(true);
            let size = a.get("size").and_then(|n| n.as_u64()).unwrap_or(0);
            // a post's list may leave the type out: anything not marked as an item or a link is a file
            let not_file = if post { kind.ends_with("itemAttachment") || kind.ends_with("referenceAttachment") } else { !kind.ends_with("fileAttachment") };
            if not_file || inline || self.attachment_max == 0 || size > self.attachment_max || kept + size > self.mail_max {
                continue;
            }
            kept += size;
            let aid = a.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let data = if post {
                match self.get_bytes(entity, s, &format!("{}/{}/$value", base, crate::path_encode(aid))).await {
                    Ok(bytes) => crate::assets::base64(&bytes),
                    Err(GErr::Status(..)) => continue,
                    Err(e) => return Err(e),
                }
            } else {
                let mut full = self.get(entity, s, &format!("{}/{}", base, crate::path_encode(aid))).await?;
                match full.get_mut("contentBytes").map(Value::take) {
                    Some(Value::String(data)) => data,
                    _ => return Err(GErr::Status(200, "attachmentWithoutContent".into())),
                }
            };
            let mime = a.get("contentType").and_then(|c| c.as_str()).filter(|c| !c.is_empty()).unwrap_or("application/octet-stream");
            files.push(json!({"name": name, "mime": mime, "data": data}));
        }
        Ok(files)
    }

    pub fn by_id_url(&self, s: &Settings, mb: &Mailbox, raw: &str) -> String {
        format!("{}/messages/{}?$select={},{}&$expand={}", s.user_path(&mb.address), crate::path_encode(raw), SELECT, DETAIL,
            expand_property(SENT_PROPERTY_ID))
    }

    /// A message looked up by its id (a retry, or `@removed` in a folder's
    /// delta): gone or in Deleted Items is a removal; anywhere else, its facts.
    /// `left`: the folder it was reported gone from. Moved to a folder of the
    /// person's own, a mail stays what it was, sent or received.
    #[allow(clippy::too_many_arguments)]
    pub async fn by_id(&self, entity: &str, s: &Settings, mb: &Mailbox, raw: &str, left: Option<&str>, selected: &[&str], filed: Filed<'_>) -> Result<Change, GErr> {
        let id = mb.pid(raw);
        let m = match self.get(entity, s, &self.by_id_url(s, mb, raw)).await {
            Ok(m) => m,
            Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
            Err(e) => return Err(e),
        };
        let [inbox, sent, deleted] = self.folder_ids(entity, s, mb).await?;
        let parent = m.get("parentFolderId").and_then(|p| p.as_str()).unwrap_or_default();
        if !deleted.is_empty() && parent == deleted {
            return Ok(Change::Remove { id });
        }
        // older than the start date (moved out of a folder, never synced): not one of ours
        let start = s.start_date.as_deref().and_then(start_time);
        let received = m.get("receivedDateTime").and_then(|r| r.as_str()).and_then(basewright_expr::normalize_datetime);
        if let (Some(start), Some(received)) = (start, received) {
            if received < start {
                return Ok(Change::Remove { id });
            }
        }
        let is_sent = if !sent.is_empty() && parent == sent {
            true
        } else if !inbox.is_empty() && parent == inbox {
            false
        } else {
            match left {
                Some(folder) => folder == "sentitems",
                None => filed.sent(&id) || sent_copy(&m, &mb.address),
            }
        };
        let (name, folder) = if is_sent { ("sent", "sentitems") } else { ("inbox", "inbox") };
        if mb.folders.is_some() && !selected.contains(&name) {
            return Ok(Change::Skip { id });
        }
        self.message(entity, s, mb, folder, &m, true, filed).await
    }

    /// One page of one folder's delta.
    pub async fn user_page<K: Sink>(&self, entity: &str, s: &Settings, mb: &Mailbox, folder: &str, url: &str, selected: &[&str], filed: Filed<'_>, sink: &mut K) -> Result<(String, bool), GErr> {
        let page = self.get(entity, s, url).await?;
        for m in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(raw) = m.get("id").and_then(|i| i.as_str()) else { continue };
            let r = if m.get("@removed").is_some() { self.by_id(entity, s, mb, raw, Some(folder), selected, filed).await } else { self.message(entity, s, mb, folder, m, false, filed).await };
            sink.take(item_change(&mb.pid(raw), r)?).await.map_err(GErr::Host)?;
        }
        match (page.get("@odata.nextLink").and_then(|l| l.as_str()), page.get("@odata.deltaLink").and_then(|l| l.as_str())) {
            (Some(next), _) => Ok((next.to_string(), true)),
            (None, Some(delta)) => Ok((delta.to_string(), false)),
            (None, None) => Err(GErr::Status(200, "noNextOrDeltaLink".into())),
        }
    }

    // ---- reading a group mailbox

    /// One page of a group: the posts at or after the watermark, the oldest
    /// `GROUP_POSTS` of them. Hands over the changes, and returns the new watermark and
    /// whether more is waiting.
    pub async fn group_page<K: Sink>(&self, entity: &str, s: &Settings, mb: &Mailbox, watermark: &str, filed: Filed<'_>, sink: &mut K) -> Result<(String, bool), GErr> {
        let gid = mb.group_id.as_deref().filter(|g| !g.is_empty()).ok_or_else(|| GErr::Status(400, "groupWithoutId".into()))?;
        let start = s.start_date.as_deref().and_then(start_time).unwrap_or_default();
        let (wm_at, wm_id) = match watermark.split_once('|') {
            Some((at, id)) if !at.is_empty() => (at.to_string(), id.to_string()),
            _ => (start, String::new()),
        };
        // the threads delivered to at or after the watermark: Graph lists them
        // newest first and cannot filter on the time, so the listing stops at the first older one
        let mut threads: Vec<Value> = vec![];
        let mut next = Some(format!("{}/threads?$select={}&$top=25", s.group_path(gid), THREAD_SELECT));
        let mut listed = 0;
        'pages: while let Some(url) = next.take() {
            if listed == GROUP_THREAD_PAGES {
                return Err(GErr::Status(413, format!("more than {} conversations to read; choose a later start date", GROUP_THREAD_PAGES * 25)));
            }
            listed += 1;
            let page = self.get(entity, s, &url).await?;
            for t in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
                let at = t.get("lastDeliveredDateTime").and_then(|d| d.as_str()).and_then(basewright_expr::normalize_datetime).unwrap_or_default();
                if at < wm_at {
                    break 'pages;
                }
                threads.push(t.clone());
            }
            next = page.get("@odata.nextLink").and_then(|l| l.as_str()).filter(|l| l.starts_with(&format!("{}/", s.graph()))).map(String::from);
        }
        // Their posts at or after the watermark. A filtered mailbox can pass its
        // last post without classifying it again. Failed reads still retry by id.
        // Only the oldest are kept while reading: a post holds its whole text.
        let most = GROUP_POSTS.min(self.page);
        let mut more = false;
        let mut posts: Vec<(String, String, Value, Value)> = vec![];
        let oldest = |posts: &mut Vec<(String, String, Value, Value)>| {
            // the oldest first: taking the newest and moving past them would strand the older ones
            posts.sort_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
            let over = posts.len() > most;
            posts.truncate(most);
            over
        };
        for t in &threads {
            let tid = t.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let mut url = format!("{}/threads/{}/posts?$select={}", s.group_path(gid), crate::path_encode(tid), POST_SELECT);
            for _ in 0..GROUP_POST_PAGES {
                let page = self.get(entity, s, &url).await?;
                for p in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
                    let at = p.get("receivedDateTime").and_then(|d| d.as_str()).and_then(basewright_expr::normalize_datetime).unwrap_or_default();
                    let pid = p.get("id").and_then(|i| i.as_str()).unwrap_or_default().to_string();
                    let post_position = (at.as_str(), pid.as_str());
                    let watermark = (wm_at.as_str(), wm_id.as_str());
                    if post_position > watermark || (post_position == watermark && !mb.known_only()) {
                        posts.push((at, pid, p.clone(), t.clone()));
                    }
                }
                match page.get("@odata.nextLink").and_then(|l| l.as_str()) {
                    Some(next) if next.starts_with(&format!("{}/", s.graph())) => url = next.to_string(),
                    _ => break,
                }
            }
            if posts.len() > most * 4 {
                more |= oldest(&mut posts);
            }
        }
        more |= oldest(&mut posts);
        for (_, pid, p, t) in &posts {
            let tid = t.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let id = mb.pid(&format!("{}|{}", tid, pid));
            sink.take(item_change(&id, self.post(entity, s, mb, gid, t, p, &id, filed).await)?).await.map_err(GErr::Host)?;
        }
        let position = match posts.last() {
            Some((at, pid, _, _)) => format!("{}|{}", at, pid),
            None => format!("{}|{}", wm_at, wm_id),
        };
        Ok((position, more))
    }

    /// The change for one group post (`t`: its thread).
    #[allow(clippy::too_many_arguments)]
    pub async fn post(&self, entity: &str, s: &Settings, mb: &Mailbox, gid: &str, t: &Value, p: &Value, id: &str, filed: Filed<'_>) -> Result<Change, GErr> {
        let mut facts = post_facts(t, p);
        facts.insert("mailbox".into(), json!(mb.address));
        facts.insert("mailboxes".into(), json!(mb.address));
        // A group has no Sent Items: a post written from the group's own domain is the business's
        // own mail (OUT), anything else came in. Exact domain, never a suffix.
        let domain = |a: &str| a.rsplit_once('@').map(|(_, d)| d.trim().to_lowercase()).unwrap_or_default();
        let ours = facts.get("from").and_then(|f| f.as_str()).is_some_and(|f| !domain(f).is_empty() && domain(f) == domain(&mb.address));
        facts.insert("direction".into(), json!(if ours { "OUT" } else { "IN" }));
        if filed.filed(id) {
            return Ok(mb.upsert(id.to_string(), facts, None));
        }
        let has_attachments = p["hasAttachments"].as_bool() == Some(true);
        self.mail_change(mb, id.to_string(), facts, has_attachments.then(|| {
            let tid = t.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let pid = p.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let base = format!("{}/threads/{}/posts/{}/attachments", s.group_path(gid), crate::path_encode(tid), crate::path_encode(pid));
            (entity, s, base, true)
        })).await
    }

    /// A group post asked for again by its id (`<thread>|<post>`).
    pub async fn group_by_id(&self, entity: &str, s: &Settings, mb: &Mailbox, raw: &str, filed: Filed<'_>) -> Result<Change, GErr> {
        let id = mb.pid(raw);
        let gid = mb.group_id.as_deref().unwrap_or_default();
        let Some((tid, pid)) = raw.split_once('|') else { return Ok(Change::Failed { id, error: "not a group post id".into() }) };
        let t = match self.get(entity, s, &format!("{}/threads/{}?$select={}", s.group_path(gid), crate::path_encode(tid), THREAD_SELECT)).await {
            Ok(t) => t,
            Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
            Err(e) => return Err(e),
        };
        let p = match self.get(entity, s, &format!("{}/threads/{}/posts/{}?$select={}", s.group_path(gid), crate::path_encode(tid), crate::path_encode(pid), POST_SELECT)).await {
            Ok(p) => p,
            Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
            Err(e) => return Err(e),
        };
        self.post(entity, s, mb, gid, &t, &p, &id, filed).await
    }

    /// "Check connection": a token, then one message of each mailbox. Plain words saying which step failed.
    pub async fn check_connection(&self, entity: &str) -> Result<String, String> {
        let s = self.settings(entity)?;
        self.token(entity, &s).await.map_err(|e| match e {
            GErr::SignIn(w) => format!("Sign-in failed: {}.", w),
            e => format!("{}.", capitalised(&e.words())),
        })?;
        if s.mailboxes.is_empty() {
            return Err("Signed in, but no mailbox is chosen yet.".into());
        }
        let app = matches!(s.auth, Auth::App { .. });
        let mut said = vec![];
        for mb in &s.mailboxes {
            let url = match mb.kind {
                Kind::User => format!("{}/mailFolders/inbox/messages?$top=1&$select=id", s.user_path(&mb.address)),
                Kind::Group => format!("{}/conversations?$top=1", s.group_path(mb.group_id.as_deref().unwrap_or_default())),
            };
            match self.get(entity, &s, &url).await {
                Ok(v) => {
                    let n = v.get("value").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                    let what = if mb.kind == Kind::Group { "conversation" } else { "message" };
                    said.push(format!("read {} {}{} from {}", n, what, if n == 1 { "" } else { "s" }, mb.address));
                }
                Err(GErr::Status(404, _)) => return Err(format!("Signed in, but the mailbox {} was not found. Check the mailbox address.", mb.address)),
                Err(GErr::Status(401 | 403, _)) if mb.kind == Kind::Group => {
                    return Err(format!("Signed in, but {} is a group and reading it needs an administrator's sign-in that approves group access.", mb.address))
                }
                Err(GErr::Status(401 | 403, _)) if app => {
                    return Err(format!(
                        "Signed in, but the app may not read the mailbox {}. {}.",
                        mb.address, APP_ACCESS
                    ))
                }
                Err(GErr::Status(401 | 403, _)) => return Err(format!("Signed in, but the signed-in account may not open {}. Ask for Full Access to it in Exchange.", mb.address)),
                Err(GErr::SignIn(w)) => return Err(format!("Sign-in failed: {}.", w)),
                Err(e) => return Err(format!("{}.", capitalised(&e.words()))),
            }
        }
        Ok(format!("Connected: signed in and {}.", said.join("; ")))
    }

    /// One page of one stream. Streams still paging go first, then streams
    /// never read, then, round by round, each stream in turn. A mailbox that
    /// cannot be read is noted (`<address>.error`) and passed over; the
    /// others go on.
    pub async fn next<K: Sink>(&self, entity: &str, options: &Map<String, Value>, position: &BTreeMap<String, String>, filed: Filed<'_>, sink: &mut K) -> Result<Page, String> {
        let s = self.settings(entity)?;
        let start = s.start_date.as_deref().and_then(start_time).ok_or_else(|| format!("{} has no start date: no mail is read until one is set", entity))?;
        if s.mailboxes.is_empty() {
            return Err(format!("{} has no mailbox chosen", entity));
        }
        let missing_known = |mb: &Mailbox| mb.known_only() && !options.contains_key("known");
        let mut pos: BTreeMap<_, _> = s.mailboxes.iter().filter(|mb| missing_known(mb))
            .map(|mb| (format!("{}.error", mb.address), KNOWN_REQUIRED.into())).collect();
        let list: Vec<_> = streams(&s, options).into_iter().filter(|(mb, _)| !missing_known(mb)).collect();
        if list.is_empty() {
            return Ok(Page { position: pos, more: false });
        }
        let keys: Vec<String> = list.iter().map(|(mb, sub)| mb.key(sub)).collect();
        let state = |k: &str| position.get(&format!("{}.state", k)).map(String::as_str);
        let (i, starts_round) = if let Some(i) = keys.iter().position(|k| state(k) == Some("next")) {
            (i, false)
        } else if let Some(i) = keys.iter().position(|k| !position.contains_key(k)) {
            (i, true)
        } else {
            let last = position.get("last").and_then(|l| keys.iter().position(|k| k == l));
            (last.map(|i| (i + 1) % keys.len()).unwrap_or(0), true)
        };
        let (mb, sub) = list[i];
        let key = &keys[i];
        let saved = position.get(key).cloned().unwrap_or_default();
        let read = match mb.kind {
            Kind::User => {
                let url = if saved.is_empty() {
                    // read before, but its link was lost: from shortly before the last complete read
                    let again = position.get(&format!("{}.read", key)).and_then(|at| at.parse::<u64>().ok())
                        .and_then(|at| start_time(&crate::iso(at.saturating_sub(READ_AGAIN_MS))));
                    let start = again.filter(|again| *again > start).unwrap_or(start);
                    format!("{}/mailFolders/{}/messages/delta?$select={}&$filter=receivedDateTime%20ge%20{}", s.user_path(&mb.address), sub, SELECT, start)
                } else {
                    saved.clone()
                };
                // a saved link is only ever followed to Graph itself
                if !url.starts_with(&format!("{}/", s.graph())) {
                    return Err(format!("the saved link for {} does not lead to Microsoft Graph; clear the position to start again", key));
                }
                self.user_page(entity, &s, mb, sub, &url, &mb.effective_folders(options), filed, sink).await
            }
            Kind::Group => self.group_page(entity, &s, mb, &saved, filed, sink).await,
        };
        let paging = match read {
            Ok((link, paging)) => {
                pos.insert(key.clone(), link);
                pos.insert(format!("{}.state", key), if paging { "next" } else { "delta" }.to_string());
                pos.insert(format!("{}.ok", mb.address), crate::now());
                pos.insert(format!("{}.failed", key), String::new());
                if !paging {
                    pos.insert(format!("{}.read", key), crate::unix_millis().to_string());
                }
                // another folder of this mailbox may still fail
                let failed = list.iter().zip(&keys).filter(|((other, _), k)| other.address == mb.address && *k != key)
                    .find_map(|(_, k)| position.get(&format!("{}.failed", k)).filter(|e| !e.is_empty()));
                pos.insert(format!("{}.error", mb.address), failed.cloned().unwrap_or_default());
                if starts_round {
                    pos.insert("last".into(), key.clone());
                }
                let unread = keys.iter().any(|k| k != key && !position.contains_key(k));
                return Ok(Page { position: pos, more: paging || unread || keys.last() != Some(key) });
            }
            Err(e) if e.stops_pull() => return Err(e.words()),
            // read this folder afresh, next; what is filed already is known by its id
            Err(e) if e.place_lost() && !saved.is_empty() && mb.kind == Kind::User => {
                pos.insert(key.clone(), String::new());
                pos.insert(format!("{}.state", key), "next".into());
                pos.insert("last".into(), key.clone());
                return Ok(Page { position: pos, more: true });
            }
            Err(e) => e,
        };
        // this mailbox cannot be read now: note it, keep its place, go on with the others
        pos.insert(key.clone(), saved);
        pos.insert(format!("{}.state", key), "delta".into());
        pos.insert(format!("{}.failed", key), paging.words());
        pos.insert(format!("{}.error", mb.address), paging.words());
        pos.insert("last".into(), key.clone());
        let unread = keys.iter().any(|k| k != key && !position.contains_key(k));
        Ok(Page { position: pos, more: unread || keys.last() != Some(key) })
    }

    pub async fn fetch<K: Sink>(&self, entity: &str, options: &Map<String, Value>, ids: &[String], filed: Filed<'_>, sink: &mut K) -> Result<(), String> {
        let s = self.settings(entity)?;
        for id in ids {
            // `<address>|<raw>`, or a raw id of the mailbox kept from before lists
            let Some((mb, raw)) = mailbox_for_id(&s, id) else {
                sink.take(Change::Failed { id: id.clone(), error: "its mailbox is no longer chosen".into() }).await?;
                continue;
            };
            if mb.known_only() && !options.contains_key("known") {
                continue;
            }
            let r = match mb.kind {
                Kind::User => self.by_id(entity, &s, mb, raw, None, &mb.effective_folders(options), filed).await,
                Kind::Group => self.group_by_id(entity, &s, mb, raw, filed).await,
            };
            sink.take(item_change(id, r).map_err(|e| e.words())?).await?;
        }
        Ok(())
    }
}

