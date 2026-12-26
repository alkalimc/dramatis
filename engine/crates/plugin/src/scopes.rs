//! The same catalogue drives negotiation, consent and RPC dispatch.
use crate::manifest::{Manifest, plugin_name_ok};
use plugin_api::{Guest, Principal};
use serde::Deserialize;
use std::collections::BTreeSet;

pub const EVENTS: &[&str] = &[
    "app.started",
    "corpus.opened",
    "save.opened",
    "save.closed",
    "channel.opened",
    "channel.members_changed",
    "message.committed",
    "message.changed",
    "message.delta",
    "turn.completed",
    "world.time_changed",
    "audio.started",
    "audio.ended",
    "view.activated",
    "timer.fired",
];
pub const QUERIES: &[&str] = &[
    "corpus.catalog",
    "corpus.get_info",
    "corpus.search",
    "people.get",
    "people.list",
    "channel.get",
    "channel.members",
    "messages.recent",
    "messages.search",
    "world.get_time",
    "plugin_state.get",
];
pub const ACTIONS: &[&str] = &[
    "notification.show",
    "presentation.play",
    "event.schedule",
    "event.trigger",
    "conversation.share",
    "conversation.interject",
    "conversation.request_turn",
    "plugin_state.set",
    "plugin_state.local",
];
pub const VIEWS: &[&str] = &[
    "chat.background",
    "chat.overlay",
    "chat.portrait",
    "chat.message_attachment",
    "chat.toolbar",
    "sidebar.panel",
    "navigation.page",
    "settings.section",
];

#[derive(Default, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capabilities {
    pub required: Vec<String>,
    pub optional: Vec<String>,
    #[serde(skip)]
    pub terminal: bool,
}

fn known(key: &str, terminal: bool) -> bool {
    match key {
        "client.desktop" | "events.audio.started" | "events.audio.ended" => {
            return !terminal;
        }
        "client.terminal" => return terminal,
        _ if terminal && key.starts_with("views.") => return false,
        _ => {}
    }
    matches!(
        key,
        "tools.register" | "state.save" | "actors.register" | "rpc"
    ) || [
        ("events.", EVENTS),
        ("queries.", QUERIES),
        ("actions.", ACTIONS),
        ("views.", VIEWS),
    ]
    .iter()
    .any(|(prefix, options)| {
        key.strip_prefix(prefix)
            .is_some_and(|v| options.contains(&v))
    })
}

impl Capabilities {
    pub fn missing(&self) -> Option<String> {
        self.required
            .iter()
            .find(|s| !known(s, self.terminal))
            .cloned()
    }
    pub fn supported(&self) -> Vec<&str> {
        self.required
            .iter()
            .chain(&self.optional)
            .map(String::as_str)
            .filter(|s| known(s, self.terminal))
            .collect()
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub events: Vec<String>,
    pub queries: Vec<String>,
    pub actions: Vec<String>,
    pub views: Vec<String>,
    /// Off by default. A background grant can name direct conversations or all channels.
    pub background: Vec<String>,
}

type PermissionList<'a> = (
    &'static str,
    &'static str,
    &'a mut Vec<String>,
    &'static [&'static str],
);

impl Permissions {
    fn lists(&mut self) -> [PermissionList<'_>; 4] {
        [
            ("event", "events", &mut self.events, EVENTS),
            ("query", "queries", &mut self.queries, QUERIES),
            ("action", "actions", &mut self.actions, ACTIONS),
            ("view", "views", &mut self.views, VIEWS),
        ]
    }
    pub fn checked(mut self, caps: &Capabilities, actors: &[Guest]) -> Result<Self, String> {
        let mut names = BTreeSet::new();
        if actors.len() > 16
            || actors.iter().any(|a| {
                !plugin_name_ok(&a.id)
                    || !names.insert(&a.id)
                    || a.name.trim().is_empty()
                    || a.name.chars().count() > 48
                    || a.name.chars().any(char::is_control)
                    || a.persona.len() > 4096
            })
        {
            return Err("invalid or duplicate guest actor".into());
        }
        for (prefix, plural, list, allowed) in self.lists() {
            list.sort();
            list.dedup();
            for key in list.iter().filter(|s| !allowed.contains(&s.as_str())) {
                let capability = format!("{plural}.{key}");
                if !caps.optional.contains(&capability) && !caps.required.contains(&capability) {
                    return Err(format!("unknown {prefix} {key}"));
                }
            }
            list.retain(|k| allowed.contains(&k.as_str()));
        }
        self.background.sort();
        self.background.dedup();
        if self.background.len() > 32
            || self
                .background
                .iter()
                .any(|s| s.trim().is_empty() || s.len() > 128 || s.chars().any(char::is_control))
        {
            return Err("invalid background scope".into());
        }
        Ok(self)
    }
    pub fn scopes(&self) -> Vec<String> {
        let mut scopes = Vec::new();
        for (kind, values) in [
            ("event", &self.events),
            ("query", &self.queries),
            ("action", &self.actions),
            ("view", &self.views),
            ("background", &self.background),
        ] {
            scopes.extend(values.iter().map(|v| format!("{kind}:{v}")));
        }
        scopes
    }
    pub fn restrict(&mut self, grants: &BTreeSet<String>) {
        for (kind, _, list, _) in self.lists() {
            list.retain(|s| grants.contains(&format!("{kind}:{s}")));
        }
        self.background
            .retain(|s| grants.contains(&format!("background:{s}")));
    }
}

impl Manifest {
    pub(crate) fn principal(&self) -> Principal {
        Principal {
            plugin: self.name.clone(),
            revision: self.instance,
            grants: self.requested(),
            guests: self.actors.clone(),
            state_version: self.state_version,
        }
    }
}

#[test]
fn future_permissions_require_declared_capabilities_and_never_grant_access() {
    for group in ["events", "queries", "actions", "views"] {
        let future: Permissions =
            serde_json::from_value(serde_json::json!({ (group): ["future"] })).unwrap();
        assert!(
            future
                .clone()
                .checked(&Capabilities::default(), &[])
                .is_err()
        );
        let key = format!("{group}.future");
        for required in [true, false] {
            let mut caps = Capabilities::default();
            if required {
                caps.required.push(key.clone());
            } else {
                caps.optional.push(key.clone());
            }
            assert_eq!(caps.missing(), required.then(|| key.clone()));
            assert!(caps.supported().is_empty());
            assert_eq!(
                future.clone().checked(&caps, &[]).unwrap(),
                Permissions::default()
            );
        }
    }
}
