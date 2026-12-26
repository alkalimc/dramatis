//! Endpoint profiles and roles: the shape of `$SERMO_HOME/endpoints.toml`.
//!
//! The user adds **profiles** (an OpenAI-style or an Anthropic-style endpoint) and points
//! each **role** at one model of one profile. The file holds no secret: a profile's API key lives only in the
//! system keychain (service `sermo`, account `profile.<name>`).
//!
//! ```toml
//! [[profile]]
//! name = "example"                     # unique; also the keychain account suffix
//! base_url = "https://api.example.com/v1"
//! wire_api = "/v1/responses"           # "/v1/chat/completions" | "/v1/responses" | "anthropic"
//!
//! [[profile.model]]                    # zero or more; every key but `id` is optional
//! id = "model-a"
//! forced_tool = true                   # honours a forced `tool_choice`
//! context_window = 128000              # tokens; second trigger for rolling a segment
//! cache_min_prefix = 1024              # shortest cacheable prefix, tokens
//! cache_breakpoints = 0                # 0 = automatic prefix caching, 1..=4 = explicit
//! price_in = 1.0                       # any currency per any token count: only the
//! price_in_cached = 0.1                #   ratios to price_in are used
//! price_in_cache_write = 1.25          # messages only: writing a cache entry
//! price_out = 4.0
//! billing = "token"                    # "token" (default) | "request": a flat fee per call
//! native_tools = true                  # false: Sermo encodes tools in text
//! vision = true                        # false: pictures are described, never sent
//! max_image_bytes = 90000              # a picture over this many base64 bytes is shrunk
//!
//! [roles]                              # absent = no chat model: the app runs as a library
//! chat = { profile = "example", model = "model-a" }
//! tts = { profile = "example", model = "tts-1" }                          # optional
//! host = { profile = "example", model = "model-b" }                       # optional
//! persona = { profile = "example", model = "model-a", reasoning = "high" }  # optional
//! ```
//!
//! `host` is the model of the in-world terminal assistant; absent, the host uses `chat`.
//!
//! `billing = "request"` marks a model billed per call whatever its size: the app never
//! rolls a segment for token cost, records no quota points for its calls (a request is not
//! a token price), and the offline persona generator sends its larger material budget.
//! The key is edited in the file only.
//!
//! Chat and host share one registry. `native_tools = false` encodes calls and
//! results as text in Sermo. Omitted or true uses the endpoint's wire protocol.
//! `forced_tool` is independent. An endpoint can accept native calls without
//! allowing a specific call to be forced.
//!
//! `vision = false` marks a model that cannot take pictures: an attached picture reaches it
//! as a note that one was attached. Left out, pictures are sent, and an endpoint that
//! refuses one is remembered until the app restarts. `max_image_bytes` is for endpoints
//! that cap the size of a request; a picture is always scaled to a longest side first.
//!
//! Absent optional keys stay absent when written back (TOML has no null).
//!
//! The offline persona generator reads the same file (only `roles.persona` and the
//! profile it names), so this doc comment is the shape both sides agree on.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use specta::Type;

/// The whole file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct Endpoints {
    #[serde(rename = "profile", default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub roles: Option<Roles>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// API root including the version segment (`…/v1`); `GET {base_url}/models` lists
    /// its models on every wire.
    pub base_url: String,
    pub wire_api: WireApi,
    #[serde(rename = "model", default)]
    pub models: Vec<Model>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WireApi {
    /// `POST {base_url}/chat/completions`
    #[serde(rename = "/v1/chat/completions", alias = "chat")]
    Chat,
    /// `POST {base_url}/responses`
    #[serde(rename = "/v1/responses", alias = "responses")]
    Responses,
    /// `POST {base_url}/messages`, Anthropic-style: `x-api-key` and `anthropic-version`
    /// headers, explicit `cache_control` breakpoints, `output_config.effort` for reasoning.
    #[serde(rename = "anthropic", alias = "messages")]
    Messages,
}

/// What is known about one model on one profile. Unknown fields fall back to parameters
/// (`cost.c`, `cost.o`) or to the conservative behaviour (no forced tool).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub forced_tool: Option<bool>,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub cache_min_prefix: Option<u32>,
    #[serde(default)]
    pub cache_breakpoints: Option<u8>,
    #[serde(default)]
    pub price_in: Option<f64>,
    #[serde(default)]
    pub price_in_cached: Option<f64>,
    /// Writing a cache entry (Anthropic-style wire); absent: the `cost.w` parameter.
    #[serde(default)]
    pub price_in_cache_write: Option<f64>,
    #[serde(default)]
    pub price_out: Option<f64>,
    /// How the model is charged. Absent: per token.
    #[serde(default)]
    pub billing: Option<Billing>,
    /// `false`: Sermo sends and reads tool calls as text. Absent: native.
    #[serde(default)]
    pub native_tools: Option<bool>,
    /// `false`: the model cannot take pictures; they are described to it in words instead
    /// of sent. Absent: sent, and a refusal is learned from the endpoint's answer.
    #[serde(default)]
    pub vision: Option<bool>,
    /// Most bytes of base64 text one picture may take; larger ones are shrunk until they
    /// fit. Absent: only the longest side is limited (`picture.max_side`). For an endpoint
    /// that caps the whole request.
    #[serde(default)]
    pub max_image_bytes: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// By input and output tokens, at the model's prices.
    Token,
    /// A fixed fee per call; call size costs nothing.
    Request,
}

impl Model {
    /// Whether a call costs the same whatever it carries.
    pub fn per_request(&self) -> bool {
        self.billing == Some(Billing::Request)
    }

    /// Whether pictures may be sent to this model.
    pub fn sees(&self) -> bool {
        self.vision != Some(false)
    }

    /// Whether the app should handle tools as text.
    pub fn emulated_tools(&self) -> bool {
        self.native_tools == Some(false)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    /// Every runtime call made by persons: direct, group, ask, openings, interjections,
    /// wrap-up. Also the host's calls when `host` is absent.
    pub chat: Role,
    /// Every runtime call made as or for the host. Absent: the host uses `chat`.
    #[serde(default)]
    pub host: Option<Role>,
    /// Read-aloud (`/audio/speech`). Absent: no play button.
    #[serde(default)]
    pub tts: Option<Role>,
    /// Maintainer-only offline persona generation. The app never reads it.
    #[serde(default)]
    pub persona: Option<Role>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub profile: String,
    pub model: String,
    /// Passed as the endpoint's reasoning parameter; one value per session, never per call.
    /// Absent: send none and let the endpoint default.
    #[serde(default)]
    pub reasoning: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    // Keep diagnostics, but never keep the source line (it could contain a key).
    #[error("endpoints file: {0}")]
    Parse(String),
    #[error("endpoints file: {0}")]
    Write(#[from] toml::ser::Error),
    #[error("invalid or reserved profile name")]
    InvalidProfileName,
    #[error("invalid model API address")]
    InvalidAddress,
    #[error("a model is defined twice in one profile")]
    DuplicateModel,
    #[error("invalid model price or price ratio")]
    InvalidPrice,
    #[error("profile `{0}` is defined twice")]
    DuplicateProfile(String),
    #[error("role `{role}` names profile `{profile}`, which is not defined")]
    UnknownProfile { role: &'static str, profile: String },
}

/// Profile names double as account names on case-insensitive credential stores.
pub fn valid_profile_name(name: &str) -> bool {
    !name.trim().is_empty()
        && !name.trim().eq_ignore_ascii_case(crate::port::PROXY_ACCOUNT)
        && !name.chars().any(char::is_control)
}

fn address(text: &str) -> Option<url::Url> {
    let text = text.trim();
    // Do not let the URL parser repair a missing authority or an embedded credential.
    let (_, rest) = text.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains(['@', '%'])
        || authority.ends_with(':')
        || text.contains('\\')
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    (matches!(url.scheme(), "https" | "http") && url.has_host() && url.port() != Some(0))
        .then_some(url)
}

pub fn valid_base_url(text: &str) -> bool {
    address(text).is_some()
}

/// A credential may follow a gateway path change, but never a change of server.
pub fn same_origin(first: &str, second: &str) -> bool {
    address(first)
        .zip(address(second))
        .is_some_and(|(a, b)| a.origin() == b.origin())
}

/// URL parsing canonicalizes IPv4 spellings and IPv6 literals first.
pub fn loopback_host(host: &str) -> bool {
    let host = host
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']');
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

impl Profile {
    pub fn is_local(&self) -> bool {
        address(&self.base_url).is_some_and(|url| url.host_str().is_some_and(loopback_host))
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.checked_address().map(drop)
    }

    /// The validated credential scope contains only scheme, host and effective port.
    pub fn credential_origin(&self) -> Result<String, Error> {
        Ok(self.checked_address()?.origin().ascii_serialization())
    }

    fn checked_address(&self) -> Result<url::Url, Error> {
        if !valid_profile_name(&self.name) {
            return Err(Error::InvalidProfileName);
        }
        let url = address(&self.base_url).ok_or(Error::InvalidAddress)?;
        let mut ids = BTreeSet::new();
        if !self.models.iter().all(|m| ids.insert(&m.id)) {
            return Err(Error::DuplicateModel);
        }
        for model in &self.models {
            let input = model.price_in.unwrap_or(1.0);
            if !input.is_finite()
                || input <= 0.0
                || [
                    model.price_in_cached,
                    model.price_in_cache_write,
                    model.price_out,
                ]
                .into_iter()
                .flatten()
                .any(|v| v < 0.0 || !(v / input).is_finite())
            {
                return Err(Error::InvalidPrice);
            }
        }
        Ok(url)
    }
}

impl Endpoints {
    /// Parse and check references. Model ids a role names need not be listed on the
    /// profile: a model name may be typed by hand when `/models` is unreachable.
    pub fn from_toml(text: &str) -> Result<Self, Error> {
        let parsed: Self = toml::from_str(text).map_err(|e| Error::Parse(e.message().into()))?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn to_toml(&self) -> Result<String, Error> {
        self.validate()?;
        Ok(toml::to_string(self)?)
    }

    pub fn validate(&self) -> Result<(), Error> {
        let mut seen = BTreeSet::new();
        for p in &self.profiles {
            p.validate()?;
            if !seen.insert(p.name.to_ascii_lowercase()) {
                return Err(Error::DuplicateProfile(p.name.clone()));
            }
        }
        if let Some(roles) = &self.roles {
            let named = [
                ("chat", Some(&roles.chat)),
                ("host", roles.host.as_ref()),
                ("tts", roles.tts.as_ref()),
                ("persona", roles.persona.as_ref()),
            ];
            for (role, r) in named {
                if let Some(r) = r
                    && self.profile(&r.profile).is_none()
                {
                    return Err(Error::UnknownProfile {
                        role,
                        profile: r.profile.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }
}

/// The same operations in the desktop and terminal editors. Discovery uses
/// the selected connection's authentication and never becomes a chat wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct EndpointPreset {
    pub name: String,
    pub wire_api: Option<WireApi>,
}

pub fn presets() -> Vec<EndpointPreset> {
    [
        ("chat", Some(WireApi::Chat)),
        ("models", None),
        ("responses", Some(WireApi::Responses)),
        ("anthropic", Some(WireApi::Messages)),
    ]
    .into_iter()
    .map(|(name, wire_api)| EndpointPreset {
        name: name.into(),
        wire_api,
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same keys, tables and value kinds as the maintainer's file; neutral names.
    const MAINTAINER_SHAPE: &str = include_str!("../tests/endpoints.toml");

    #[test]
    fn price_ratios_must_be_finite_and_nonnegative() {
        for (line, valid) in [
            ("price_in = nan", false),
            ("price_in = 0.0", false),
            ("price_in_cached = -1.0", false),
            ("price_out = inf", false),
            ("price_in_cache_write = -inf", false),
            ("price_in = 1e-300\nprice_out = 1e300", false),
            ("price_in = 1.0\nprice_in_cached = 0.0", true),
        ] {
            assert_eq!(
                Endpoints::from_toml(&MAINTAINER_SHAPE.replace("vision = true", line)).is_ok(),
                valid,
                "{line}"
            );
        }
    }

    #[test]
    fn parses_the_maintainer_shape() {
        let e = Endpoints::from_toml(MAINTAINER_SHAPE).unwrap();
        assert_eq!(e.profiles.len(), 1);
        let p = &e.profiles[0];
        assert_eq!(p.wire_api, WireApi::Responses);
        assert_eq!(
            p.models,
            vec![Model {
                id: "model-a".into(),
                forced_tool: Some(true),
                cache_breakpoints: Some(0),
                vision: Some(true),
                max_image_bytes: Some(90_000),
                ..Model::default()
            }]
        );
        let roles = e.roles.as_ref().unwrap();
        assert_eq!(roles.chat.model, "model-a");
        assert_eq!(roles.chat.reasoning, None);
        assert_eq!(
            roles.persona.as_ref().unwrap().reasoning.as_deref(),
            Some("high")
        );
        assert!(roles.tts.is_none());
        assert_eq!(roles.host.as_ref().unwrap().model, "model-b");
    }

    #[test]
    fn rejects_invalid_profiles_on_read_and_write() {
        let mut file = Endpoints::from_toml(MAINTAINER_SHAPE).unwrap();
        for name in ["(proxy)", " (PrOxY) ", " ", "name\u{7f}"] {
            file.profiles[0].name = name.into();
            assert!(matches!(file.to_toml(), Err(Error::InvalidProfileName)));
            assert!(Endpoints::from_toml(&MAINTAINER_SHAPE.replace("primary", name)).is_err());
        }
        for url in [
            "http://",
            "http:///v1",
            "https://a:70000",
            "ssh://host",
            "http://user@host",
            "https://a:0",
            "https://a:",
            "https://%61",
            "https://a\\b",
            "https://a b",
        ] {
            assert!(!valid_base_url(url), "{url}");
        }
        assert!(same_origin(
            "https://EXAMPLE.com/p?a=1",
            "https://example.com:443/v1"
        ));
        assert!(same_origin("http://[::1]/p", "http://[::1]:80"));
        assert!(!same_origin("https://a", "http://a"));
        assert!(!same_origin("https://a", "https://a:8080"));
        assert!(!same_origin("", ""));
        for line in [
            "vision = 1",
            "vison = true",
            "max_image_bytes = -1",
            "max_image_bytes = 4294967296",
            "max_image_bytes = true",
            "cache_breakpoints = 256",
            "api_key = 'private-fixture'",
            "[[profile.model]]\nid = 'model-a'",
        ] {
            let text = MAINTAINER_SHAPE
                .replace("max_image_bytes = 90000", "")
                .replace("cache_breakpoints = 0", "")
                .replace("vision = true", line);
            let err = Endpoints::from_toml(&text).unwrap_err();
            assert!(!err.to_string().contains("private-fixture"));
            assert!(!format!("{err:?}").contains("private-fixture"));
        }
    }

    #[test]
    fn parses_an_anthropic_style_profile() {
        let e = Endpoints::from_toml(
            r#"
[[profile]]
name = "second"
base_url = "https://llm2.example.invalid/v1"
wire_api = "messages"

[[profile.model]]
id = "model-b"
cache_breakpoints = 3
price_in = 4.0
price_in_cached = 0.2
price_in_cache_write = 5.0
price_out = 20.0

[roles]
chat = { profile = "second", model = "model-b" }
persona = { profile = "second", model = "model-b", reasoning = "high" }
"#,
        )
        .unwrap();
        let p = &e.profiles[0];
        assert_eq!(p.wire_api, WireApi::Messages);
        assert_eq!(p.models[0].price_in_cache_write, Some(5.0));
        assert_eq!(Endpoints::from_toml(&e.to_toml().unwrap()).unwrap(), e);
    }

    #[test]
    fn billing_defaults_to_tokens() {
        let e = Endpoints::from_toml(
            "[[profile]]\nname='a'\nbase_url='http://localhost'\nwire_api='chat'\n\
             [[profile.model]]\nid='t'\n[[profile.model]]\nid='r'\nbilling='request'\n",
        )
        .unwrap();
        let m = &e.profiles[0].models;
        assert!(!m[0].per_request() && m[1].per_request());
        assert!(Endpoints::from_toml("[[profile]]\nname='a'\nbase_url='http://localhost'\nwire_api='chat'\n[[profile.model]]\nid='t'\nbilling='free'\n").is_err());
    }

    #[test]
    fn round_trips() {
        let e = Endpoints::from_toml(MAINTAINER_SHAPE).unwrap();
        let text = e.to_toml().unwrap();
        assert!(
            text.contains("[[profile]]") && text.contains("[[profile.model]]"),
            "{text}"
        );
        assert_eq!(Endpoints::from_toml(&text).unwrap(), e);

        let full = Endpoints {
            profiles: [
                ("first", WireApi::Chat),
                ("second", WireApi::Responses),
                ("third", WireApi::Messages),
            ]
            .into_iter()
            .map(|(name, wire_api)| {
                let mut p = Profile {
                    name: name.into(),
                    base_url: "https://example.invalid/v1".into(),
                    wire_api,
                    models: vec![],
                };
                p.models.push(Model {
                    id: "m".into(),
                    forced_tool: Some(false),
                    context_window: Some(1000),
                    cache_min_prefix: Some(10),
                    cache_breakpoints: Some(4),
                    price_in: Some(1.0),
                    price_in_cached: Some(0.25),
                    price_in_cache_write: Some(1.25),
                    price_out: Some(4.0),
                    billing: Some(Billing::Request),
                    native_tools: Some(false),
                    vision: Some(false),
                    max_image_bytes: Some(90_000),
                });
                p
            })
            .collect(),
            roles: Some(Roles {
                chat: Role {
                    profile: "first".into(),
                    model: "m".into(),
                    reasoning: None,
                },
                host: Some(Role {
                    profile: "second".into(),
                    model: "m".into(),
                    reasoning: Some("low".into()),
                }),
                tts: Some(Role {
                    profile: "second".into(),
                    model: "m".into(),
                    reasoning: None,
                }),
                persona: None,
            }),
        };
        assert_eq!(
            Endpoints::from_toml(&full.to_toml().unwrap()).unwrap(),
            full
        );
    }

    #[test]
    fn empty_file_is_library_form() {
        let e = Endpoints::from_toml("").unwrap();
        assert!(e.profiles.is_empty() && e.roles.is_none());
    }

    #[test]
    fn rejects_bad_references_and_unknown_keys() {
        let dup = "[[profile]]\nname='a'\nbase_url='http://localhost'\nwire_api='chat'\n".repeat(2);
        assert!(matches!(
            Endpoints::from_toml(&dup),
            Err(Error::DuplicateProfile(_))
        ));
        assert!(matches!(
            Endpoints::from_toml(&dup.replacen("name='a'", "name='A'", 1)),
            Err(Error::DuplicateProfile(_))
        ));
        let dangling = "[roles]\nchat = { profile = 'nope', model = 'm' }\n";
        assert!(matches!(
            Endpoints::from_toml(dangling),
            Err(Error::UnknownProfile { role: "chat", .. })
        ));
        let dangling_host = "[[profile]]\nname='a'\nbase_url='http://localhost'\nwire_api='chat'\n\
                             [roles]\nchat = { profile = 'a', model = 'm' }\n\
                             host = { profile = 'nope', model = 'm' }\n";
        assert!(matches!(
            Endpoints::from_toml(dangling_host),
            Err(Error::UnknownProfile { role: "host", .. })
        ));
        // A key in the file must never be silently accepted and ignored.
        let secret =
            "[[profile]]\nname='a'\nbase_url='http://localhost'\nwire_api='chat'\napi_key='k'\n";
        assert!(matches!(Endpoints::from_toml(secret), Err(Error::Parse(_))));
        let wire = "[[profile]]\nname='a'\nbase_url='http://localhost'\nwire_api='grpc'\n";
        assert!(Endpoints::from_toml(wire).is_err());
    }

    #[test]
    fn legacy_profile_names_upgrade_without_changing_the_model_protocol() {
        for (old, new) in [
            ("chat", "/v1/chat/completions"),
            ("responses", "/v1/responses"),
            ("messages", "anthropic"),
        ] {
            let text = MAINTAINER_SHAPE.replace("responses", old);
            let original = Endpoints::from_toml(&text).unwrap();
            let updated = original.to_toml().unwrap();
            assert!(updated.contains(&format!("wire_api = {new:?}")));
            assert_eq!(Endpoints::from_toml(&updated).unwrap(), original);
        }
        assert!(
            Endpoints::from_toml(&MAINTAINER_SHAPE.replace("responses", "/v1/models")).is_err()
        );
    }

    #[test]
    fn endpoint_choices_keep_discovery_separate_from_generation() {
        let options = presets();
        assert_eq!(
            options
                .iter()
                .map(|p| (p.name.as_str(), p.wire_api))
                .collect::<Vec<_>>(),
            [
                ("chat", Some(WireApi::Chat)),
                ("models", None),
                ("responses", Some(WireApi::Responses)),
                ("anthropic", Some(WireApi::Messages)),
            ]
        );
    }
}
