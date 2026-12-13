//! Push app records into named calendars. The native host supplies provider
//! calls and sign-in. Neither this module nor its contract depends on HTTP.
mod contract;
mod event;
pub mod service;
mod storage;
mod worker;

pub(crate) use contract::{check, expressions};
pub(crate) use storage::DDL;
pub use event::{Event, ShowAs};
pub use storage::{Account, Calendar, Settings, SettingsStore};
pub use worker::{preview, resolve, send_one, tick, Resolution};

use std::time::Duration;

/// A provider's answer. An empty successful tag lookup is distinct from
/// either an unsuccessful lookup or an event known to be gone. Use Unknown
/// when a write may have taken effect, even when no response arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome<T> {
    Done(T),
    NotDone { retryable: bool, retry_after: Option<Duration> },
    Unknown,
    Gone,
    SignInRefused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEvent {
    pub id: String,
    pub revision: Option<String>,
    /// Leave the attendee empty if the provider cannot identify the app's
    /// own attendee. The complete guest list goes in `guests`.
    pub event: Event,
    pub guests: Vec<Guest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    pub address: String,
    pub name: Option<String>,
    pub kind: Option<String>,
}

impl Guest {
    pub fn new(address: impl Into<String>) -> Self {
        Self { address: address.into(), name: None, kind: Some("required".into()) }
    }
}

#[derive(Clone, Copy)]
pub struct Destination<'a> {
    pub account: &'a Account,
    pub calendar_id: &'a str,
    /// Recheck the switch, dispatch time and budget before a provider request,
    /// including follow-up requests after authentication or pagination.
    pub allow_request: Option<&'a dyn Fn() -> bool>,
}

pub trait Provider: Send + Sync {
    /// Return calendars owned by this account that it can edit.
    fn list_calendars(&self, account: &Account) -> Outcome<Vec<Choice>>;
    fn find_by_tag(&self, to: Destination<'_>, tag: &str) -> Outcome<Option<RemoteEvent>>;
    fn get(&self, to: Destination<'_>, id: &str) -> Outcome<RemoteEvent>;
    /// The app's fixed offset in minutes is available when formatting event times.
    fn create(&self, to: Destination<'_>, tag: &str, transaction_id: &str, event: &Event, app_title: &str, offset_min: i32) -> Outcome<RemoteEvent>;
    /// Replace all managed fields and the guest list. Leave other fields alone.
    fn update(&self, to: Destination<'_>, id: &str, revision: Option<&str>, event: &Event, guests: &[Guest], offset_min: i32) -> Outcome<()>;
    fn delete(&self, to: Destination<'_>, id: &str, revision: Option<&str>) -> Outcome<()>;
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
