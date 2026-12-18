//! Native calendar settings and the screen's Microsoft device sign-in.
use crate::{connector_m365 as m365, connector_m365_calendar::MicrosoftCalendar};
use basewright_core::{
    calendars::{
        service::{Host, SignIn},
        Account, Outcome, Provider, SettingsStore,
    },
    ApiErr, App,
};
use serde_json::json;
use std::{collections::HashMap, path::Path, sync::Mutex};

pub(crate) struct CalendarHost {
    store: SettingsStore,
    microsoft: MicrosoftCalendar,
    pending: Mutex<HashMap<String, Pending>>,
}

#[derive(Clone)]
struct Pending {
    code: m365::DeviceCode,
    expires_at: i64,
    next_poll: i64,
}

impl Pending {
    fn public(&self) -> SignIn {
        SignIn::Pending {
            verification_uri: self.code.verification_uri.clone(),
            user_code: self.code.user_code.clone(),
            expires_at: self.expires_at,
        }
    }
}

impl CalendarHost {
    pub(crate) fn new(data: &Path, production: bool) -> Self {
        let target = m365::target_of(&json!({
            "signin_client_id": basewright_core::env::get("BASEWRIGHT_CALENDAR_CLIENT_ID"),
            "signin_tenant": basewright_core::env::get("BASEWRIGHT_CALENDAR_TENANT"),
        }))
        .expect("the built-in Microsoft client id is configured");
        Self::with_target(data, production, target)
    }

    pub(crate) fn with_target(data: &Path, production: bool, target: m365::Target) -> Self {
        Self {
            store: SettingsStore::new(data, production),
            microsoft: MicrosoftCalendar::new(data, target),
            pending: Mutex::default(),
        }
    }

    /// Use the database's live contract. The server may be between approving
    /// a change and publishing the matching contract file on disk.
    pub(crate) fn tick(&self, database: &str) -> Result<(), ApiErr> {
        let db = crate::backends::open(database).map_err(|_| {
            (
                500,
                "calendar_database",
                "The database could not be opened".into(),
                None,
            )
        })?;
        let Some(yaml) = basewright_core::changes::read_current_yaml(&db).map_err(|_| {
            (
                500,
                "calendar_contract",
                "The live contract could not be read".into(),
                None,
            )
        })?
        else {
            return Ok(());
        };
        let contract = basewright_core::changes::parse_and_check(&yaml).map_err(|_| {
            (
                500,
                "calendar_contract",
                "The live contract could not be loaded".into(),
                None,
            )
        })?;
        basewright_core::set_clock(&contract);
        let app = App {
            db,
            contract,
            contract_path: String::new(),
            throttle: Default::default(),
            files: None,
        };
        basewright_core::calendars::tick(&app, &self.microsoft, &self.store, || self.clock())
    }

    fn begin(&self, account: &Account) -> Outcome<SignIn> {
        let Ok(code) = self.microsoft.start() else {
            return failed();
        };
        let now = self.clock();
        let flow = Pending {
            expires_at: now.saturating_add(ms(code.expires_in)),
            next_poll: now.saturating_add(ms(code.interval.max(1))),
            code,
        };
        let public = flow.public();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, flow| flow.expires_at > now);
        pending.insert(account.id.clone(), flow);
        Outcome::Done(public)
    }

    fn poll(&self, account: &Account) -> Outcome<SignIn> {
        // The service's settings claim serializes start, poll and removal.
        // The in-memory map is never locked while talking to Microsoft.
        let now = self.clock();
        let flow = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&account.id)
            .cloned();
        let Some(mut flow) = flow else {
            return Outcome::Done(match (&account.user_id, &account.address) {
                (Some(user), Some(address)) if account.signed_in => SignIn::Connected {
                    user_id: user.clone(),
                    address: address.clone(),
                },
                _ => SignIn::Disconnected,
            });
        };
        if flow.expires_at <= now {
            self.remove_pending(account);
            return Outcome::Done(SignIn::Expired);
        }
        if flow.next_poll > now {
            return Outcome::Done(flow.public());
        }

        match self.microsoft.poll(&flow.code.device_code) {
            poll @ (m365::Poll::Pending | m365::Poll::SlowDown) => {
                if poll == m365::Poll::SlowDown {
                    flow.code.interval = flow.code.interval.saturating_add(5);
                }
                flow.next_poll = self.clock().saturating_add(ms(flow.code.interval.max(1)));
                let public = flow.public();
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(account.id.clone(), flow);
                Outcome::Done(public)
            }
            m365::Poll::Done {
                refresh_token,
                access_token,
                ..
            } => {
                self.remove_pending(account);
                let Some((user_id, address)) = self.microsoft.identity(&access_token) else {
                    return failed();
                };
                match self
                    .microsoft
                    .connect(account, &user_id, &address, &refresh_token)
                {
                    Outcome::Done(true) => Outcome::Done(SignIn::Connected { user_id, address }),
                    Outcome::Done(false) => Outcome::Done(SignIn::DifferentUser),
                    _ => failed(),
                }
            }
            result => {
                self.remove_pending(account);
                match result {
                    m365::Poll::Declined => Outcome::Done(SignIn::Refused),
                    m365::Poll::Expired => Outcome::Done(SignIn::Expired),
                    _ => failed(),
                }
            }
        }
    }

    fn remove_pending(&self, account: &Account) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&account.id);
    }
}

impl Host for CalendarHost {
    fn settings(&self) -> &SettingsStore {
        &self.store
    }

    fn provider(&self) -> &dyn Provider {
        &self.microsoft
    }

    fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn> {
        if account.provider != "microsoft365" {
            return failed();
        }
        if start {
            self.begin(account)
        } else {
            self.poll(account)
        }
    }

    fn remove_sign_in(&self, account: &Account) -> Outcome<()> {
        self.remove_pending(account);
        self.microsoft.forget(account)
    }
}

fn failed() -> Outcome<SignIn> {
    Outcome::NotDone {
        retryable: false,
        retry_after: None,
    }
}

fn ms(seconds: u64) -> i64 {
    seconds.saturating_mul(1000).min(i64::MAX as u64) as i64
}
