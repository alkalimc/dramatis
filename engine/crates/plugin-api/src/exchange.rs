//! Typed boundary between the process host and the current application.
//! A child never supplies its own principal, save generation or source channel.
use crate::PackInfo;
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub persona: String,
}

#[derive(Clone, Debug)]
pub struct Principal {
    pub plugin: String,
    pub revision: u64,
    pub grants: Vec<String>,
    pub guests: Vec<Guest>,
    pub state_version: Option<u16>,
}

impl Principal {
    pub fn allows(&self, grant: &str) -> bool {
        self.grants.iter().any(|g| g == grant)
    }
}

/// Captured at message projection time. Never accepted from the child.
#[derive(Clone, Debug)]
pub struct Anchor {
    pub id: String,
    pub fingerprint: String,
}

/// Lifecycle and UI events. Only the host can choose a recipient.
pub struct Signal {
    pub pack: PackInfo,
    pub epoch: u64,
    pub event: &'static str,
    pub channel: Option<String>,
    pub payload: Value,
    pub anchor: Option<Anchor>,
    pub target: Option<(String, u64)>,
}

#[derive(Clone)]
pub struct Invocation {
    pub principal: Principal,
    pub epoch: u64,
    pub channel: Option<String>,
    pub event_id: String,
    pub event: String,
    pub anchor: Option<Anchor>,
}

pub type ExchangeResult = Result<Value, &'static str>;

pub trait Broker: Send + Sync {
    fn epoch(&self) -> u64;
    fn permits(&self, call: &Invocation) -> bool;
    fn exchange(&self, call: &Invocation, method: &str, args: &Value) -> ExchangeResult;
}
