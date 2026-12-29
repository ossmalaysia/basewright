//! Sending webhook deliveries from the native program. What to send, the
//! signature and retries are the core's (`basewright_core::webhooks`); this
//! file is only the network.
use basewright_core::webhooks::{self, Outcome, Post};
use basewright_core::Connection;
use serde_json::Value;

/// Posts one delivery; answers the status code, or why there was none.
pub trait Transport {
    fn post(&self, p: &Post) -> Result<u16, String>;
}

/// The real network.
pub struct Http;
impl Transport for Http {
    fn post(&self, p: &Post) -> Result<u16, String> {
        // short timeouts, and never a redirect: a delivery goes only to the address that was checked
        let agent = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(10)).redirects(0).build();
        let mut req = agent.post(&p.url);
        for (k, v) in &p.headers {
            req = req.set(k, v);
        }
        match req.send_bytes(&p.body) {
            Ok(r) => Ok(r.status()),
            Err(ureq::Error::Status(code, _)) => Ok(code),
            // its text begins with the whole address, which can hold a key and is not for the delivery log
            Err(ureq::Error::Transport(e)) => Err([Some(e.kind().to_string()), e.message().map(String::from)].into_iter().flatten().collect::<Vec<_>>().join(": ")),
        }
    }
}

/// One pass sends for about this long at most; what is left waits for the next.
pub const BUDGET_MS: u64 = 5_000;

/// Sends what is due, a slice at a time. `lock`: the process's write lock,
/// held only while the database is read and written, never during a send.
pub fn deliver_for(db: &Connection, contract: &Value, transport: &dyn Transport, lock: Option<&crate::performance::WriteQueue>, budget_ms: u64) -> usize {
    if contract.get("webhooks").is_none() && webhooks::next_due(db).is_none() {
        return 0;
    }
    let started = basewright_core::unix_millis();
    let guard = || lock.map(|l| l.lock("Webhook delivery"));
    let due = {
        let _w = guard();
        webhooks::due(db, webhooks::SEND_SLICE)
    };
    let env = |k: &str| basewright_core::env::get(k);
    let mut n = 0;
    for d in due {
        if basewright_core::unix_millis().saturating_sub(started) > budget_ms {
            break;
        }
        if !{
            let _w = guard();
            webhooks::claim(db, &d)
        } {
            continue;
        }
        let outcome = match webhooks::prepare(contract, &d, &env, basewright_core::unix_millis() / 1000) {
            Ok(p) => match transport.post(&p) {
                Ok(code) => webhooks::outcome_of(code),
                Err(e) => Outcome::Retry(e),
            },
            Err(e) => Outcome::Failed(e),
        };
        let _w = guard();
        webhooks::delivered(db, &d, outcome);
        n += 1;
    }
    n
}
