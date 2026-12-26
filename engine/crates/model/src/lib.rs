//! Resolve an application profile into a provider-neutral request endpoint.
//! Hosts supply credentials independently of protocol selection and pricing.

use api::endpoints::{Model, Profile, WireApi};
use llm::{Caps, Endpoint, Protocol, Result, Secret};

/// Resolve a profile's API key. Local endpoints may use no key.
pub trait Keys: Send + Sync {
    fn get(&self, profile: &str) -> Result<Option<Secret>>;
}

/// Keys held in memory.
#[derive(Debug, Default, Clone)]
pub struct StaticKeys(pub Vec<(String, Secret)>);

impl Keys for StaticKeys {
    fn get(&self, profile: &str) -> Result<Option<Secret>> {
        Ok(self
            .0
            .iter()
            .find(|(p, _)| p == profile)
            .map(|(_, k)| k.clone()))
    }
}

pub fn protocol(wire: WireApi) -> Protocol {
    match wire {
        WireApi::Chat => Protocol::OpenAiChat,
        WireApi::Responses => Protocol::OpenAiResponses,
        WireApi::Messages => Protocol::AnthropicMessages,
    }
}

/// The endpoint of a profile and model. `key` is the profile's, if it has one.
pub fn endpoint(profile: &Profile, model: &Model, key: Option<Secret>) -> Endpoint {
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
        let k = keys.get("p").unwrap().unwrap();
        assert_eq!(k.expose(), "k");
        assert_eq!(k.expose().as_ptr(), keys.0[0].1.expose().as_ptr());
        assert!(keys.get("q").unwrap().is_none());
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
