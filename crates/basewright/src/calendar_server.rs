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
use std::path::Path;

pub(crate) struct CalendarHost {
    store: SettingsStore,
    microsoft: MicrosoftCalendar,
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
}

impl Host for CalendarHost {
    fn settings(&self) -> &SettingsStore {
        &self.store
    }

    fn provider(&self) -> &dyn Provider {
        &self.microsoft
    }

    fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn> {
        self.microsoft.sign_in(account, start)
    }

    fn remove_sign_in(&self, account: &Account) -> Outcome<()> {
        self.microsoft.remove_sign_in(account)
    }
}
