//! Sending on this server: the shared client's (`graph::send`), plus personal
//! connections, which only this server has.
use super::{mail, MailPuller};
use basewright_core::connectors::graph::block_on;
use basewright_core::connectors::graph::send::{admin_choice, attachment_error, refused, sender_choice_error, token_failure, APP_REFUSED};
use basewright_core::connectors::sending::{Lookup, Message, SendAuthority, SendOutcome, Sender};
use basewright_core::App;
use serde_json::{Map, Value};

pub(super) use basewright_core::connectors::graph::send::RECONNECT;

#[cfg(test)]
#[path = "connector_m365_send_tests.rs"]
mod tests;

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
}

impl Sender for MailPuller {
    fn connector(&self) -> &'static str { mail::NAME }
    fn signin_error(&self) -> Option<&'static str> { Some(RECONNECT) }
    fn refuses_all(&self, error: &str) -> bool { error == RECONNECT || error.starts_with(APP_REFUSED) }

    fn ready(&self, entity: &str, _: &Map<String, Value>) -> Result<(), String> {
        self.send_settings(entity).map(|_| ())
    }

    fn employee_send_as(&self, entity: &str, _: &Map<String, Value>, mailbox: &str) -> Result<(), String> {
        self.client.employee_send_as(entity, mailbox)
    }

    fn send_employee(&self, entity: &str, options: &Map<String, Value>, message: &Message, require_thread: bool) -> SendOutcome {
        if let Err(error) = Sender::employee_send_as(self, entity, options, &message.from) {
            return refused(error);
        }
        block_on(self.client.send_mail(entity, message, Some(require_thread)))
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
        block_on(self.client.send_mail(entity, message, None))
    }

    fn send_via(&self, app: &App, entity: &str, _: &Map<String, Value>, message: &Message, personal: Option<&str>) -> SendOutcome {
        // The queue records the selected connection. Check it again before dispatch
        // in case a connection was added or removed while preparing the message.
        match self.personal_for(app, &message.from, &message.authority) {
            Err(error) => return refused(error),
            Ok(current) if current.as_deref() != personal => return refused(RECONNECT.into()),
            Ok(_) => {}
        }
        match personal {
            Some(id) => self.send_personal(app, id, message),
            None => block_on(self.client.send_mail(entity, message, None)),
        }
    }

    fn lookup(&self, entity: &str, _: &Map<String, Value>, mailbox: &str, tag: &str, since: &str) -> Lookup {
        block_on(self.client.find_sent(entity, mailbox, tag, since))
    }
}

impl MailPuller {
    fn send_personal(&self, app: &App, id: &str, message: &Message) -> SendOutcome {
        let mail = match block_on(self.client.compose(message, false)) {
            Ok(mail) => mail,
            Err(outcome) => return outcome,
        };
        let Some(store) = &self.personal else { return refused(RECONNECT.into()) };
        store.send(app, self, id, &message.from, |url, token, refresh, rotated| {
            block_on(self.client.post_mail(url, token, &mail, message, &[Some(refresh), Some(rotated)], true))
        }).unwrap_or_else(token_failure)
    }
}
