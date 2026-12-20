//! Send through Graph and find the tagged copy in Sent Items.
use super::{mail, mailbox_for_id, mailboxes_of, read_body, retry_after_seconds, Auth, GErr, Kind, MailPuller, Settings};
use basewright_core::assets::base64;
use basewright_core::connectors::sending::{Attachment, Lookup, Message, Reply, SendAuthority, SendOutcome, Sender, TAG_HEADER};
use basewright_core::{is_email, path_encode, App};
use serde_json::{json, Map, Value};
use std::fmt::Write;
use std::time::Duration;

#[cfg(test)]
#[path = "connector_m365_send_tests.rs"]
mod tests;

pub const SEND_SCOPE: &str = "Mail.Send.Shared";
// The property name is stored on sent items and used to reconcile existing sends.
pub(super) const SENT_PROPERTY_ID: &str = "String {00020386-0000-0000-C000-000000000046} Name X-Keelson-Send";
const SEND_MAIL_INLINE_ATTACHMENT_MAX_BYTES: usize = 3 * 1024 * 1024;
const MIME_SEND_MAX_REQUEST_CHARS: usize = 4 * 1024 * 1024;
pub(super) const RECONNECT: &str = "Sign in again to allow sending";
const GROUP: &str = "Microsoft 365 group mailboxes cannot send email";

/// Graph cannot list Send As rights. These are the addresses an owner can choose.
pub fn can_send_from(raw: &Value, token: Option<&Value>) -> Vec<String> {
    let mailboxes = mailboxes_of(raw);
    let account = token.and_then(|t| t.pointer("/account/address")).and_then(Value::as_str);
    let mut list = vec![];
    for address in account.into_iter().chain(mailboxes.iter().filter(|m| m.kind == Kind::User).map(|m| m.address.as_str())) {
        if address_ok(address) && !mailboxes.iter().any(|m| m.kind == Kind::Group && m.address.eq_ignore_ascii_case(address)) {
            let address = address.to_ascii_lowercase();
            if !list.contains(&address) { list.push(address); }
        }
    }
    list
}

pub(super) fn address_ok(address: &str) -> bool {
    is_email(address) && !address.chars().any(|c| c.is_control() || ",;<>".contains(c))
}

pub(super) fn scope_allows_send(token: &Value) -> bool {
    token["scopes"].as_str().is_some_and(|scopes| scopes.split_whitespace().any(|s| {
        s.trim_start_matches("https://graph.microsoft.com/").eq_ignore_ascii_case(SEND_SCOPE)
    }))
}

fn named_value<'a>(item: &'a Value, list: &str, key: &str, name: &str) -> Option<&'a str> {
    item[list].as_array()?.iter().find_map(|v| {
        if !v[key].as_str()?.eq_ignore_ascii_case(name) { return None; }
        v["value"].as_str().map(str::trim).filter(|s| !s.is_empty())
    })
}

fn header<'a>(item: &'a Value, name: &str) -> Option<&'a str> {
    named_value(item, "internetMessageHeaders", "name", name)
}

fn property<'a>(item: &'a Value, id: &str) -> Option<&'a str> {
    named_value(item, "singleValueExtendedProperties", "id", id)
}

pub(super) fn send_tag(item: &Value) -> Option<&str> {
    property(item, SENT_PROPERTY_ID).or_else(|| header(item, TAG_HEADER))
}

pub(super) fn expand_property(id: &str) -> String {
    path_encode(&format!("singleValueExtendedProperties($filter=id eq '{}')", id))
}

impl MailPuller {
    pub(crate) fn personal_for(&self, app: &App, mailbox: &str, authority: &SendAuthority) -> Result<Option<String>, String> {
        let Some(store) = &self.personal else { return Ok(None) };
        let tenant = self.admin_tenant(&app.contract)?;
        let accounts = store.accounts(&app.db, tenant.as_deref()).map_err(|e| e.2)?;
        let Some(account) = accounts.into_iter().find(|a| a.address().eq_ignore_ascii_case(mailbox)) else { return Ok(None) };
        if !authority.allows(account.owner()) {
            return Err(format!("Only {} can send from their own connection; it must be drafted for or approved by them", mailbox));
        }
        Ok(Some(account.id))
    }

    fn send_settings(&self, entity: &str) -> Result<(Value, Settings, Value), String> {
        let raw = self.raw(entity).map_err(|_| RECONNECT)?;
        let settings = Settings::parse(&raw).map_err(|_| RECONNECT)?;
        if !matches!(settings.auth, Auth::SignIn { .. }) {
            return Err(RECONNECT.into());
        }
        let token = self.signed_in(entity)?.filter(|t| {
            scope_allows_send(t) && t["refresh_token"].as_str().is_some_and(|s| !s.is_empty())
        }).ok_or(RECONNECT)?;
        Ok((raw, settings, token))
    }

    fn original(&self, reply: &Reply) -> Option<Value> {
        if reply.connector != mail::NAME { return None; }
        let settings = self.settings(&reply.entity).ok()?;
        let (mb, id) = mailbox_for_id(&settings, reply.provider_id.as_deref()?)?;
        if mb.kind != Kind::User { return None; }
        let url = format!("{}/messages/{}?$select=internetMessageId,internetMessageHeaders&$expand={}",
            settings.user_path(&mb.address), path_encode(id), expand_property("String 0x1039"));
        self.get(&reply.entity, &settings, &url).ok()
    }
}

impl Sender for MailPuller {
    fn connector(&self) -> &'static str { mail::NAME }
    fn signin_error(&self) -> Option<&'static str> { Some(RECONNECT) }

    fn ready(&self, entity: &str, _: &Map<String, Value>) -> Result<(), String> {
        self.send_settings(entity).map(|_| ())
    }

    fn employee_send_as(&self, entity: &str, _: &Map<String, Value>, mailbox: &str) -> Result<(), String> {
        let (raw, _, saved) = self.send_settings(entity)?;
        if employee_choice(&raw, &saved, mailbox) { Ok(()) } else { Err(sender_choice_error(mailbox)) }
    }

    fn send_employee(&self, entity: &str, options: &Map<String, Value>, message: &Message, require_thread: bool) -> SendOutcome {
        if let Err(error) = self.employee_send_as(entity, options, &message.from) {
            return refused(error);
        }
        self.send_mail(entity, message, None, Some(require_thread))
    }

    fn personal_connection(&self, app: &App, entity: &str, mailbox: &str, authority: &SendAuthority) -> Result<Option<String>, String> {
        if let Some(id) = self.personal_for(app, mailbox, authority)? { return Ok(Some(id)); }
        let raw = self.raw(entity).unwrap_or_default();
        let saved = self.signed_in(entity)?;
        if admin_choice(&raw, saved.as_ref(), mailbox) {
            Ok(None)
        } else {
            Err(sender_choice_error(mailbox))
        }
    }

    fn send(&self, entity: &str, _: &Map<String, Value>, message: &Message) -> SendOutcome {
        if let Some(error) = attachment_error(message) { return refused(error); }
        let raw = self.raw(entity).unwrap_or_default();
        let saved = match self.signed_in(entity) {
            Ok(saved) => saved,
            Err(error) => return refused(error),
        };
        if !admin_choice(&raw, saved.as_ref(), &message.from) {
            return refused(sender_choice_error(&message.from));
        }
        self.send_mail(entity, message, None, None)
    }

    fn send_via(&self, app: &App, entity: &str, _: &Map<String, Value>, message: &Message, personal: Option<&str>) -> SendOutcome {
        // The queue records the selected connection. Check it again before dispatch
        // in case a connection was added or removed while preparing the message.
        match self.personal_for(app, &message.from, &message.authority) {
            Err(error) => return refused(error),
            Ok(current) if current.as_deref() != personal => return refused(RECONNECT.into()),
            Ok(_) => {}
        }
        self.send_mail(entity, message, personal.map(|id| (app, id)), None)
    }

    fn lookup(&self, entity: &str, _: &Map<String, Value>, mailbox: &str, tag: &str, since: &str) -> Lookup {
        let incomplete = Lookup::NotFound { complete: false };
        let (Ok(settings), Some(since)) = (self.settings(entity), super::start_time(since)) else { return incomplete };
        let filter = path_encode(&format!("sentDateTime ge {}", since));
        let base = format!("{}/mailFolders/SentItems/messages", settings.user_path(mailbox));
        let mut url = format!("{}?$filter={}&$select=id,sentDateTime,internetMessageId,internetMessageHeaders&$expand={}&$top=50",
            base, filter, expand_property(SENT_PROPERTY_ID));
        for _ in 0..5 {
            let Ok(page) = self.get(entity, &settings, &url) else { return incomplete };
            let Some(items) = page["value"].as_array() else { return incomplete };
            if let Some(item) = items.iter().find(|item| property(item, SENT_PROPERTY_ID) == Some(tag) || header(item, TAG_HEADER) == Some(tag)) {
                let Some(sent_at) = item["sentDateTime"].as_str().and_then(basewright_expr::normalize_datetime) else { return incomplete };
                let message_id = item["internetMessageId"].as_str().unwrap_or_default().to_string();
                return Lookup::Found { sent_at, message_id };
            }
            match page.get("@odata.nextLink") {
                None | Some(Value::Null) => return Lookup::NotFound { complete: true },
                Some(Value::String(next)) if next.starts_with(&format!("{}/", settings.graph())) => url = next.clone(),
                _ => return incomplete,
            }
        }
        incomplete
    }
}

impl MailPuller {
    fn send_mail(&self, entity: &str, message: &Message, personal: Option<(&App, &str)>, employee_thread_required: Option<bool>) -> SendOutcome {
        let require_thread = employee_thread_required.unwrap_or(false);
        if let Some(error) = attachment_error(message) { return refused(error); }
        if message.recipients.to.is_empty() || !message.recipients.to.iter().chain(&message.recipients.cc).all(|a| address_ok(a)) {
            return refused("The email needs valid To and Cc addresses and at least one To recipient".into());
        }
        let subject = if message.reply_to.is_some() && !message.subject.trim_start().get(..3).is_some_and(|s| s.eq_ignore_ascii_case("RE:")) {
            format!("RE: {}", message.subject)
        } else {
            message.subject.clone()
        };
        let mime = message.reply_to.as_ref().and_then(|reply| {
            let original = self.original(reply).unwrap_or(Value::Null);
            let stored_parent = || reply.internet_message_id.as_deref().and_then(message_id);
            let parent = if require_thread {
                stored_parent()?
            } else {
                original["internetMessageId"].as_str().and_then(message_id)
                    .or_else(|| header(&original, "Message-ID").and_then(message_id))
                    .or_else(stored_parent)?
            };
            let original_id = original["internetMessageId"].as_str().and_then(message_id)
                .or_else(|| header(&original, "Message-ID").and_then(message_id));
            let mut refs = vec![];
            if !require_thread || original_id.as_ref() == Some(&parent) {
                let references_header = header(&original, "References").or_else(|| property(&original, "String 0x1039"));
                refs = references_header.map(references).unwrap_or_default();
                if refs.is_empty() {
                    refs = header(&original, "In-Reply-To").map(references).unwrap_or_default();
                }
            }
            refs.retain(|id| id != &parent);
            refs.push(parent.clone());
            // Keep the thread root and the most recent ids.
            if refs.len() > 20 { refs.drain(1..refs.len() - 19); }
            let mime = reply_mime(message, &subject, &parent, &refs);
            (mime.len().div_ceil(3) * 4 <= MIME_SEND_MAX_REQUEST_CHARS).then(|| base64(mime.as_bytes()))
        });
        let (content_type, body) = match mime {
            Some(body) => ("text/plain", body),
            None if require_thread => return refused("Microsoft 365 could not prepare this email as a threaded reply".into()),
            None => ("application/json", json_mail(message, &subject).to_string()),
        };
        if let Some((app, id)) = personal {
            let Some(store) = &self.personal else { return refused(RECONNECT.into()) };
            return store.send(app, self, id, &message.from, |url, token, refresh, rotated| {
                self.post_mail(url, token, content_type, &body, message, &[Some(refresh), Some(rotated)], true)
            }).unwrap_or_else(token_failure);
        }
        let (raw, settings, saved) = match self.send_settings(entity) {
            Ok(s) => s,
            Err(error) => return refused(error),
        };
        let allowed = if employee_thread_required.is_some() {
            employee_choice(&raw, &saved, &message.from)
        } else {
            can_send_from(&raw, Some(&saved)).iter().any(|a| a.eq_ignore_ascii_case(&message.from))
        };
        if !allowed { return refused(sender_choice_error(&message.from)); }
        let token = match self.token(entity, &settings) {
            Ok(token) => token,
            Err(error) => return token_failure(error),
        };
        // A refresh can return fewer scopes than the saved sign-in had.
        let current = self.signed_in(entity).ok().flatten().unwrap_or_default();
        if !scope_allows_send(&current) { return refused(RECONNECT.into()); }
        let url = format!("{}/sendMail", settings.user_path(&message.from));
        let secrets = [saved["refresh_token"].as_str(), current["refresh_token"].as_str(), raw["client_secret"].as_str()];
        let result = self.post_mail(&url, &token, content_type, &body, message, &secrets, false);
        if matches!(&result, SendOutcome::Failed { code: Some(code), .. } if code == "401") {
            self.drop_token(entity, &settings);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn post_mail(&self, url: &str, token: &str, content_type: &str, body: &str, message: &Message,
        credentials: &[Option<&str>], personal: bool) -> SendOutcome {
        let response = self.poster.post(url).set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", content_type).send_bytes(body.as_bytes());
        match response {
            Ok(r) if r.status() == 202 => SendOutcome::Sent { sent_at: basewright_core::now(), message_id: String::new() },
            Ok(_) => unknown("Microsoft 365 gave an unexpected send response"),
            Err(ureq::Error::Status(403, r)) if personal && r.header("WWW-Authenticate").is_some_and(|h| {
                let header = h.to_ascii_lowercase();
                header.contains("insufficient_claims") || header.contains("insufficient_scope")
            }) => refused(RECONNECT.into()),
            Err(ureq::Error::Status(status, r)) => {
                let mut secrets = vec![Some(token), Some(body), Some(message.text.as_str()), Some(message.html.as_str())];
                secrets.extend_from_slice(credentials);
                send_failure(status, r, &message.from, &secrets)
            }
            Err(ureq::Error::Transport(e)) => match e.kind() {
                ureq::ErrorKind::Dns | ureq::ErrorKind::ProxyConnect => {
                    not_reached(format!("Microsoft 365 could not be reached to send the email ({})", e.kind()))
                }
                ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme | ureq::ErrorKind::InvalidProxyUrl | ureq::ErrorKind::ProxyUnauthorized => {
                    refused(format!("Microsoft 365 could not be reached to send the email ({})", e.kind()))
                }
                _ => unknown("Microsoft 365 did not answer the send"),
            },
        }
    }
}

fn employee_choice(raw: &Value, saved: &Value, mailbox: &str) -> bool {
    raw["send_from"].as_array().into_iter().flatten().any(|a| a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(mailbox)))
        && can_send_from(raw, Some(saved)).iter().any(|a| a.eq_ignore_ascii_case(mailbox))
}

fn admin_choice(raw: &Value, saved: Option<&Value>, mailbox: &str) -> bool {
    can_send_from(raw, saved).iter().any(|a| a.eq_ignore_ascii_case(mailbox))
        // A disconnected admin can still have choices from the previous sign-in.
        || (saved.is_none() && raw["send_from"].as_array().into_iter().flatten()
            .any(|a| a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(mailbox))))
}

fn sender_choice_error(mailbox: &str) -> String {
    format!("{} is not one of the connector's sender choices", mailbox)
}

fn attachment_error(message: &Message) -> Option<String> {
    message.attachments.iter().find(|a| a.bytes.len() > SEND_MAIL_INLINE_ATTACHMENT_MAX_BYTES)
        .map(|file| format!("The attachment {} is larger than 3 MB", file.name))
}

fn refused(error: String) -> SendOutcome {
    SendOutcome::Failed { error, code: None, retry_after: None }
}

fn token_failure(error: GErr) -> SendOutcome {
    match error {
        GErr::Reconnect(_) | GErr::NotConnected => refused(RECONNECT.into()),
        e if e.unreachable() => not_reached(e.words()),
        e => refused(e.words()),
    }
}

/// A failure before anything reached Microsoft: the queue tries again (an
/// empty `retry_after` marks it retryable without a code).
fn not_reached(error: String) -> SendOutcome {
    SendOutcome::Failed { error, code: None, retry_after: Some(Duration::ZERO) }
}

fn unknown(error: &str) -> SendOutcome {
    SendOutcome::Unknown { error: format!("{}. The email may have left. Checking Sent Items", error) }
}

fn send_failure(status: u16, response: ureq::Response, mailbox: &str, secrets: &[Option<&str>]) -> SendOutcome {
    let failed = |error, code: u16, retry_after| SendOutcome::Failed { error, code: Some(code.to_string()), retry_after };
    match status {
        401 => failed(RECONNECT.into(), status, None),
        // 504 is a gateway timeout: Microsoft may already have taken the mail, so it is not retried
        // blindly; it falls to the 5xx arm below and is looked up in Sent Items first.
        429 | 503 => {
            let retry_after = retry_after_seconds(&response);
            let (error, code) = if status == 429 {
                ("Microsoft 365 is limiting how fast email can be sent", 429)
            } else {
                ("Microsoft 365 is temporarily unavailable", 503)
            };
            failed(error.into(), code, retry_after)
        }
        500..=599 => unknown(&format!("Microsoft 365 answered {} during the send", status)),
        400 | 403 => {
            let body: Value = read_body(response).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let code = body["error"]["code"].as_str().unwrap_or_default().to_ascii_lowercase();
            let words = body["error"]["message"].as_str().unwrap_or_default();
            let error = if status == 400 {
                let mut error = words.to_string();
                for secret in secrets.iter().flatten().filter(|s| !s.is_empty()) {
                    error = error.replace(secret, "(hidden)");
                }
                let error: String = error.chars().map(|c| if c.is_control() { ' ' } else { c }).take(500).collect();
                if error.trim().is_empty() { "Microsoft 365 rejected the email (400)".into() } else { error.trim().into() }
            } else if code == "errorgroupisusedinnongroupuri" {
                GROUP.into()
            } else if code.contains("sendas") || code.contains("sendonbehalfdenied") || words.to_ascii_lowercase().contains("sendas") {
                format!("The signed-in account has no Send As right on {}", mailbox)
            } else {
                format!("Microsoft 365 refused access to {}", mailbox)
            };
            failed(error, status, None)
        }
        _ => failed(format!("Microsoft 365 refused the send ({})", status), status, None),
    }
}

fn json_mail(m: &Message, subject: &str) -> Value {
    let address = |address: &str| json!({"emailAddress": {"address": address}});
    let addresses = |list: &[String]| list.iter().map(|a| address(a)).collect::<Vec<_>>();
    let mut from = address(&m.from);
    if let Some(name) = &m.from_name {
        from["emailAddress"]["name"] = json!(name);
    }
    let (content_type, content) = if m.html.is_empty() { ("Text", &m.text) } else { ("HTML", &m.html) };
    let (name, value) = m.tag_header();
    let mut headers = vec![json!({"name": name, "value": value})];
    if m.automatic_reply {
        headers.push(json!({"name": "X-Basewright-Automated", "value": "yes"}));
    }
    let attachments: Vec<_> = m.attachments.iter().map(|a| json!({
        "@odata.type": "#microsoft.graph.fileAttachment", "name": a.name, "contentType": a.mime,
        "contentBytes": base64(&a.bytes),
    })).collect();
    json!({
        "message": {
            "subject": subject, "from": from, "toRecipients": addresses(&m.recipients.to), "ccRecipients": addresses(&m.recipients.cc),
            "body": {"contentType": content_type, "content": content}, "attachments": attachments,
            "internetMessageHeaders": headers,
            "singleValueExtendedProperties": [{"id": SENT_PROPERTY_ID, "value": value}],
        },
        "saveToSentItems": true,
    })
}

fn message_id(value: &str) -> Option<String> {
    let value = value.trim();
    let bare = value.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(value);
    let (left, right) = bare.split_once('@')?;
    if left.is_empty() || right.is_empty() || bare.len() > 950
        || !bare.bytes().all(|c| c.is_ascii_graphic() && !b"<>".contains(&c)) {
        return None;
    }
    Some(format!("<{}>", bare))
}

fn references(value: &str) -> Vec<String> {
    let mut ids = vec![];
    for id in value.split('<').skip(1).filter_map(|s| s.split_once('>')).filter_map(|(s, _)| message_id(s)) {
        if !ids.contains(&id) { ids.push(id); }
    }
    ids
}

fn header_text(value: &str) -> String {
    let flat: String = value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if flat.is_ascii() && flat.len() <= 70 && !flat.contains("=?") { return flat; }
    let mut words = vec![];
    let mut chunk = String::new();
    for c in flat.chars() {
        if chunk.len() + c.len_utf8() > 42 {
            words.push(format!("=?UTF-8?B?{}?=", base64(chunk.as_bytes())));
            chunk.clear();
        }
        chunk.push(c);
    }
    if !chunk.is_empty() { words.push(format!("=?UTF-8?B?{}?=", base64(chunk.as_bytes()))); }
    words.join("\r\n ")
}

fn mime_bytes(out: &mut String, bytes: &[u8]) {
    out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    // 57 bytes encode to one 76-character line.
    for line in bytes.chunks(57) {
        out.push_str(&base64(line));
        out.push_str("\r\n");
    }
}

fn attachment_part(out: &mut String, a: &Attachment) {
    let mime = basewright_core::files::clean_mime(&a.mime);
    let name: String = a.name.chars().take(150).map(|c| if c.is_ascii() && !c.is_control() && !matches!(c, '"' | '\\') { c } else { '_' }).collect();
    write!(out, "Content-Type: {}; name=\"{}\"\r\nContent-Disposition: attachment; filename=\"{}\"", mime, name, name).unwrap();
    if name != a.name {
        write!(out, ";\r\n filename*=UTF-8''{}", path_encode(&a.name)).unwrap();
    }
    out.push_str("\r\n");
    mime_bytes(out, &a.bytes);
}

fn reply_mime(m: &Message, subject: &str, parent: &str, refs: &[String]) -> String {
    let (tag, value) = m.tag_header();
    let mut out = format!("From: {}\r\nTo: {}\r\n", m.from, m.recipients.to.join(",\r\n "));
    if !m.recipients.cc.is_empty() {
        write!(out, "Cc: {}\r\n", m.recipients.cc.join(",\r\n ")).unwrap();
    }
    write!(out, "Subject: {}\r\nIn-Reply-To: {}\r\nReferences: {}\r\n{}: {}\r\nMIME-Version: 1.0\r\n",
        header_text(subject), parent, refs.join("\r\n "), tag, header_text(value)).unwrap();
    if m.automatic_reply {
        out.push_str("Auto-Submitted: auto-replied\r\nX-Basewright-Automated: yes\r\n");
    }
    // The boundaries cannot occur in the base64 parts.
    if !m.attachments.is_empty() {
        out.push_str("Content-Type: multipart/mixed; boundary=\"basewright-mixed\"\r\n\r\n--basewright-mixed\r\n");
    }
    out.push_str("Content-Type: multipart/alternative; boundary=\"basewright-body\"\r\n\r\n");
    for (kind, value) in [("plain", &m.text), ("html", &m.html)] {
        write!(out, "--basewright-body\r\nContent-Type: text/{}; charset=utf-8\r\n", kind).unwrap();
        mime_bytes(&mut out, value.as_bytes());
    }
    out.push_str("--basewright-body--\r\n");
    for a in &m.attachments {
        out.push_str("--basewright-mixed\r\n");
        attachment_part(&mut out, a);
    }
    if !m.attachments.is_empty() { out.push_str("--basewright-mixed--\r\n"); }
    out
}
