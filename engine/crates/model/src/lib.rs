//! Profile-based access to the model protocols. A caller binds a model once per
//! operation and works with the same request, response and events on every endpoint.
//!
//! Protocol adapters and credential-bearing endpoints stay inside this crate.
//! ```compile_fail,E0603
//! use model::{endpoint, protocol};
//! ```

use std::sync::Arc;

use api::endpoints::{Model, Profile, WireApi};
use llm::{Caps, Endpoint, Llm, Protocol, Result, Secret};
use serde::{Deserialize, Serialize};

pub use llm::{
    Effort, Error, Event, EventStream, Message, Part, Request, Response, Role, Stop, SystemBlock,
    ToolChoice, ToolSpec, Usage,
};

/// Persisted alongside the session prefix. The wire tag is opaque to the agent.
/// Its serialized names also read segments written by earlier versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    #[serde(serialize_with = "write_log_wire")]
    wire: WireApi,
    pub model: String,
}

// The serialized session prefix predates the interface labels in endpoints.toml.
// Its bytes must stay stable when a conversation is reopened.
fn write_log_wire<S: serde::Serializer>(
    wire: &WireApi,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(match wire {
        WireApi::Chat => "chat",
        WireApi::Responses => "responses",
        WireApi::Messages => "messages",
    })
}

impl Identity {
    pub fn new(profile: &Profile, id: &str) -> Self {
        Self {
            wire: profile.wire_api,
            model: id.into(),
        }
    }
}

/// User-entered ids remain usable when the server cannot list its models.
pub fn resolve(profile: &Profile, id: &str) -> Model {
    profile
        .models
        .iter()
        .find(|model| model.id == id)
        .cloned()
        .unwrap_or_else(|| Model {
            id: id.into(),
            ..Model::default()
        })
}

/// Convert the application's tool definitions once, before protocol rendering.
pub fn tools(specs: &[api::tools::ToolSpec]) -> Vec<ToolSpec> {
    specs
        .iter()
        .map(|spec| ToolSpec {
            name: spec.name.clone(),
            description: spec.description.clone(),
            schema: spec.parameters.clone(),
        })
        .collect()
}

/// Clones share the transport and credential reader. Credentials are looked up
/// when binding a call, so changing a key takes effect on the next call.
#[derive(Clone)]
pub struct Client {
    llm: Llm,
    keys: Arc<dyn Keys>,
}

impl Client {
    pub fn new(llm: Llm, keys: Arc<dyn Keys>) -> Self {
        Self { llm, keys }
    }

    pub fn with_keys(self, keys: Arc<dyn Keys>) -> Self {
        Self { keys, ..self }
    }

    fn key(&self, profile: &Profile) -> Result<Option<Secret>> {
        let origin = profile
            .credential_origin()
            .map_err(|e| Error::Invalid(e.to_string()))?;
        self.keys.get(&profile.name, &origin)
    }

    /// Listing is a profile operation and requires no selected model.
    pub async fn models(&self, profile: &Profile) -> Result<Vec<String>> {
        let key = self.key(profile)?;
        self.llm
            .models(&endpoint(profile, &Model::default(), key))
            .await
    }

    pub fn bind(&self, profile: &Profile, id: &str) -> Result<Target> {
        let model = resolve(profile, id);
        let key = self.key(profile)?;
        Ok(Target {
            llm: self.llm.clone(),
            endpoint: endpoint(profile, &model, key),
            emulated_tools: model.emulated_tools(),
        })
    }
}

/// A single model, including its resolved capabilities and credentials.
pub struct Target {
    llm: Llm,
    endpoint: Endpoint,
    emulated_tools: bool,
}

impl Target {
    pub fn has_key(&self) -> bool {
        !self.endpoint.key.is_empty()
    }

    /// A probe should report the first failure immediately.
    pub fn once(self) -> Self {
        Self {
            llm: self.llm.once(),
            ..self
        }
    }

    /// The caller supplies the instruction in text too. Return None if this
    /// model cannot reliably perform the requested operation.
    pub fn requested_tool(&self, name: &str) -> Option<ToolChoice> {
        if self.emulated_tools {
            Some(ToolChoice::Auto)
        } else {
            self.endpoint.requested_tool(name)
        }
    }

    pub async fn complete(&self, request: &Request) -> Result<Response> {
        self.llm.complete(&self.endpoint, request).await
    }

    pub async fn stream(&self, request: &Request) -> Result<EventStream> {
        self.llm.stream(&self.endpoint, request).await
    }

    pub async fn speech(&self, text: &str, voice: &str) -> Result<Vec<u8>> {
        self.llm.speech(&self.endpoint, text, voice).await
    }
}

/// Resolve a profile's API key. Local endpoints may use no key.
pub trait Keys: Send + Sync {
    /// Only the origin is needed to partition a cache. Paths, query parameters
    /// and protocol choices are never passed to a credential reader.
    fn get(&self, profile: &str, origin: &str) -> Result<Option<Secret>>;
}

/// Keys held in memory.
#[derive(Debug, Default, Clone)]
pub struct StaticKeys(pub Vec<(String, Secret)>);

impl Keys for StaticKeys {
    fn get(&self, profile: &str, _: &str) -> Result<Option<Secret>> {
        Ok(self
            .0
            .iter()
            .find(|(p, _)| p == profile)
            .map(|(_, k)| k.clone()))
    }
}

fn protocol(wire: WireApi) -> Protocol {
    match wire {
        WireApi::Chat => Protocol::OpenAiChat,
        WireApi::Responses => Protocol::OpenAiResponses,
        WireApi::Messages => Protocol::AnthropicMessages,
    }
}

/// The endpoint of a profile and model. `key` is the profile's, if it has one.
fn endpoint(profile: &Profile, model: &Model, key: Option<Secret>) -> Endpoint {
    Endpoint {
        protocol: protocol(profile.wire_api),
        base_url: profile.base_url.clone(),
        model: model.id.clone(),
        key: key.unwrap_or_default(),
        caps: Caps {
            forced_tool: model.forced_tool == Some(true),
            cache_breakpoints: model.cache_breakpoints,
            context_window: model.context_window,
            cache_min_prefix: model.cache_min_prefix,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_scoped_to_the_profile() {
        let keys = StaticKeys(vec![("p".into(), Secret::new("k"))]);
        let k = keys.get("p", "https://example.invalid").unwrap().unwrap();
        assert_eq!(k.expose(), "k");
        assert_eq!(k.expose().as_ptr(), keys.0[0].1.expose().as_ptr());
        assert!(keys.get("q", "https://example.invalid").unwrap().is_none());
    }

    #[test]
    fn a_profile_selects_its_wire_protocol_and_keeps_the_model_caps() {
        let model = Model {
            id: "m".into(),
            forced_tool: Some(true),
            cache_breakpoints: Some(2),
            context_window: Some(1000),
            cache_min_prefix: Some(512),
            ..Default::default()
        };
        for (wire_api, expected) in [
            (WireApi::Chat, Protocol::OpenAiChat),
            (WireApi::Responses, Protocol::OpenAiResponses),
            (WireApi::Messages, Protocol::AnthropicMessages),
        ] {
            let profile = Profile {
                name: "profile".into(),
                base_url: "https://user:private@example.invalid/v1".into(),
                wire_api,
                models: Vec::new(),
            };
            let ep = endpoint(&profile, &model, Some(Secret::new("sk-123")));
            assert_eq!(ep.protocol, expected);
            assert_eq!(ep.base_url, profile.base_url);
            assert_eq!(ep.model, "m");
            assert_eq!(
                ep.caps,
                Caps {
                    forced_tool: true,
                    cache_breakpoints: Some(2),
                    context_window: Some(1000),
                    cache_min_prefix: Some(512),
                }
            );
            let log = format!("{ep:?}");
            assert!(!log.contains("sk-123") && !log.contains("private"));
        }
    }
}
