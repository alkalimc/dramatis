//! The ports the engine reaches outside itself through, over the system keychain and the
//! shared LLM client.

use std::sync::Arc;
use std::time::Duration;

use api::endpoints::Profile;
use api::error::{ApiError, ApiResult};
use api::port::{KeyStore, LlmPort, NetPort, PROXY_ACCOUNT, Speech};
use api::views::{EndpointTest, NetworkMode, NetworkSetting, TestFailure};
use async_trait::async_trait;
use llm::Transport;
use llm::transport::{HttpRequest, Method};

use crate::http::{Http, Network, Proxy, host_port};
use crate::keychain::{Cached, Store, System};

/// How long a reachability probe waits for the endpoint's host.
const PROBE: Duration = Duration::from_millis(1500);
/// How long an endpoint test waits for a reply before calling it a timeout.
const TEST_LIMIT: Duration = Duration::from_secs(30);
/// Output budget of the endpoint test: enough for a word, small enough to cost nothing.
const TEST_TOKENS: u32 = 32;
/// What the test says to the model.
const TEST_TEXT: &str = "Reply with the single word: ready";
/// How much of the reply the test shows.
const TEST_SHOWN: usize = 80;

/// The system keychain, under the same service and accounts the agent reads.
pub(crate) struct Keys<S = System>(pub(crate) Cached<S>);

impl<S: Store> model::Keys for Keys<S> {
    fn get(&self, profile: &str, origin: &str) -> llm::Result<Option<llm::Secret>> {
        // Credentials for the network proxy never belong in model requests,
        // even if a hand-edited configuration bypassed profile validation.
        if !api::endpoints::valid_profile_name(profile) {
            return Err(llm::Error::Invalid("reserved profile name".into()));
        }
        self.0.get_at(profile, origin)
    }
}

fn failed(e: llm::Error) -> ApiError {
    match e {
        llm::Error::Keychain(detail) => ApiError::Keychain { detail },
        other => ApiError::Endpoint {
            detail: other.to_string(),
        },
    }
}

impl<S: Store + 'static> KeyStore for Keys<S> {
    fn observe_revision(&self, revision: u64) {
        self.0.observe_revision(revision);
    }

    fn set(&self, profile: &str, key: &str) -> ApiResult<()> {
        self.0.set(profile, key).map_err(failed)
    }

    fn exists(&self, profile: &str) -> ApiResult<bool> {
        self.0.has(profile).map_err(failed)
    }

    fn delete(&self, profile: &str) -> ApiResult<()> {
        self.0.delete(profile).map_err(failed)
    }

    fn rename(&self, from: &str, to: &str) -> ApiResult<()> {
        if !api::endpoints::valid_profile_name(from) || !api::endpoints::valid_profile_name(to) {
            return Err(ApiError::Invalid {
                field: "name".into(),
            });
        }
        self.0.rename(from, to).map_err(failed)
    }
}

/// Addresses on this computer never go through a manual proxy (a local model server).
const LOOPBACK: &str = "localhost,127.0.0.1,::1";

/// The transport's network for a saved setting. The proxy password is passed in: it comes
/// from the keychain, and only a manual proxy has one.
fn network_of(setting: &NetworkSetting, password: Option<String>) -> Network {
    let some = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
    match setting.mode {
        NetworkMode::Direct => Network::Direct,
        NetworkMode::System => Network::System,
        NetworkMode::Manual => Network::Manual(Proxy {
            url: setting.proxy.trim().to_owned(),
            username: some(&setting.username),
            password: password.filter(|_| !setting.username.trim().is_empty()),
            no_proxy: Some(match some(&setting.no_proxy) {
                Some(list) => format!("{list},{LOOPBACK}"),
                None => LOOPBACK.to_owned(),
            }),
        }),
    }
}

fn proxy_password(setting: &NetworkSetting, keys: &Keys) -> Option<String> {
    if setting.mode != NetworkMode::Manual || setting.username.trim().is_empty() {
        return None;
    }
    keys.0
        .get_at(PROXY_ACCOUNT, &setting.proxy)
        .ok()
        .flatten()
        .map(|k| k.expose().to_owned())
}

/// The real transport for a saved network choice. A choice that cannot be built (a
/// proxy address edited by hand into nonsense) leaves the system's way in place rather
/// than keeping the app from starting.
pub(crate) fn http_for(setting: &NetworkSetting, keys: &Keys) -> ApiResult<Http> {
    let network = network_of(setting, proxy_password(setting, keys));
    Http::with_network(&network)
        .or_else(|_| Http::new())
        .map_err(failed)
}

/// The voice asked for when a person has none set.
const DEFAULT_VOICE: &str = "alloy";

/// The calls that are not a session, through the shared client.
pub(crate) struct Models {
    pub(crate) client: model::Client,
}

#[async_trait]
impl LlmPort for Models {
    async fn models(&self, profile: &Profile) -> ApiResult<Vec<String>> {
        self.client.models(profile).await.map_err(failed)
    }

    async fn models_for_setup(&self, profile: &Profile, key: &str) -> ApiResult<Vec<String>> {
        let keys = model::StaticKeys(vec![(profile.name.clone(), llm::Secret::new(key))]);
        self.client
            .clone()
            .with_keys(Arc::new(keys))
            .models(profile)
            .await
            .map_err(failed)
    }

    /// The client lists no voices: the person's own choice (or the default) is what is sent.
    async fn voices(&self, _: &Profile, _: &str) -> ApiResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn probe(&self, profile: &Profile, model: &str) -> ApiResult<EndpointTest> {
        let started = std::time::Instant::now();
        let lapse = || u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        let failure = |class: TestFailure, detail: String| EndpointTest {
            ok: false,
            latency_ms: lapse(),
            reply: String::new(),
            failure: Some(class),
            detail,
        };
        let target = match self.client.bind(profile, model) {
            Ok(target) => target.once(),
            Err(e) => return Ok(failure(TestFailure::Key, e.to_string())),
        };
        if !target.has_key() && !profile.is_local() {
            return Ok(failure(TestFailure::Key, "no key is stored".into()));
        }
        let request = llm::Request {
            messages: vec![llm::Message::user(TEST_TEXT)],
            max_output: Some(TEST_TOKENS),
            ..llm::Request::default()
        };
        let sent = tokio::time::timeout(TEST_LIMIT, target.complete(&request));
        Ok(match sent.await {
            Err(_) => failure(TestFailure::Timeout, String::new()),
            Ok(Err(e)) => failure(classify(&e), shorten(&e.to_string(), 300)),
            Ok(Ok(reply)) => EndpointTest {
                ok: true,
                latency_ms: lapse(),
                reply: shorten(
                    &reply
                        .text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                    TEST_SHOWN,
                ),
                failure: None,
                detail: String::new(),
            },
        })
    }

    async fn speech(
        &self,
        profile: &Profile,
        model: &str,
        voice: Option<&str>,
        text: &str,
    ) -> ApiResult<Speech> {
        let bytes = self
            .client
            .bind(profile, model)
            .map_err(failed)?
            .speech(text, voice.unwrap_or(DEFAULT_VOICE))
            .await
            .map_err(failed)?;
        Ok(Speech {
            bytes,
            ext: "mp3".into(),
        })
    }
}

/// At most `max` characters, with an ellipsis where it was cut.
fn shorten(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}\u{2026}")
    } else {
        head
    }
}

/// What a person should fix, from what the endpoint (or the wire) said. A 404 is the
/// address when the text does not name the model, and the model when it does.
fn classify(e: &llm::Error) -> TestFailure {
    let names_model = |text: &str| text.to_lowercase().contains("model");
    match e {
        llm::Error::Http {
            status: 401 | 403, ..
        } => TestFailure::Key,
        llm::Error::Http {
            status: 404,
            message,
        } if names_model(message) => TestFailure::Model,
        llm::Error::Http {
            status: 404 | 405, ..
        } => TestFailure::Address,
        llm::Error::Http {
            status: 400 | 422,
            message,
        } if names_model(message) => TestFailure::Model,
        llm::Error::Endpoint(message) if names_model(message) => TestFailure::Model,
        llm::Error::Transport(message) => {
            let lower = message.to_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                TestFailure::Timeout
            } else {
                TestFailure::Address
            }
        }
        // A page or a service that answers 200 with something that is not the protocol.
        llm::Error::Decode(_) => TestFailure::Address,
        llm::Error::Keychain(_) => TestFailure::Key,
        _ => TestFailure::Other,
    }
}

/// Reachability is a TCP connect to the endpoint's host: nothing is sent. Plain fetches
/// (avatars) go through the shared client.
pub(crate) enum Net {
    /// The system client can be reconfigured while requests are in flight.
    Http(Arc<Http>, Arc<Keys>),
    /// Injected transports control their own connections.
    External(Arc<dyn Transport>),
}

impl Net {
    pub(crate) fn transport(&self) -> Arc<dyn Transport> {
        match self {
            Self::Http(http, _) => http.clone(),
            Self::External(transport) => transport.clone(),
        }
    }
}

#[async_trait]
impl NetPort for Net {
    async fn get(&self, url: &str) -> Result<Option<Vec<u8>>, String> {
        let reply = self
            .transport()
            .send(HttpRequest {
                method: Method::Get,
                url: url.to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
            .await
            .map_err(|e| e.to_string())?;
        match reply.status {
            200..=299 => Ok(Some(reply.body)),
            // The site answered without the file.
            400..=499 => Ok(None),
            status => Err(format!("HTTP {status}")),
        }
    }

    fn set_network(&self, setting: &NetworkSetting) -> Result<(), String> {
        if let Self::Http(http, keys) = self {
            let network = network_of(setting, proxy_password(setting, keys));
            http.set_network(&network).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    async fn reachable(&self, base_url: &str) -> bool {
        // A custom transport need not be backed by TCP. Never open a side
        // connection outside it, including from an offline test runtime.
        if matches!(self, Self::External(_)) {
            return false;
        }
        let Some((host, port)) = host_port(base_url) else {
            return false;
        };
        matches!(
            tokio::time::timeout(PROBE, tokio::net::TcpStream::connect((host.as_str(), port)))
                .await,
            Ok(Ok(_))
        )
    }
}

#[cfg(test)]
mod tests {
    use llm::{Canned, MemoryTransport, Retry};

    use super::*;

    // MemoryTransport tests must not depend on the host's credential store.
    fn test_models(client: llm::Llm) -> Models {
        Models {
            client: model::Client::new(client, Arc::new(model::StaticKeys::default())),
        }
    }

    #[tokio::test]
    async fn unavailable_key_store_stops_the_probe_before_transport() {
        struct Locked;
        impl model::Keys for Locked {
            fn get(&self, _: &str, _: &str) -> llm::Result<Option<llm::Secret>> {
                Err(llm::Error::Keychain("locked".into()))
            }
        }
        let t = Arc::new(MemoryTransport::new([]));
        let port = Models {
            client: model::Client::new(llm::Llm::new(t.clone(), Retry::none()), Arc::new(Locked)),
        };
        let result = port
            .probe(&local(api::endpoints::WireApi::Chat), "m")
            .await
            .unwrap();
        assert_eq!(result.failure, Some(TestFailure::Key));
        assert!(t.sent().is_empty());
    }

    #[tokio::test]
    async fn plain_fetches_map_the_status() {
        let t = Arc::new(MemoryTransport::new([
            Ok(Canned::ok(b"png")),
            Ok(Canned::status(404, "")),
            Ok(Canned::status(503, "")),
        ]));
        let net = crate::connect(Some(t.clone()), &NetworkSetting::default())
            .unwrap()
            .net;
        assert_eq!(net.get("http://x/a.png").await, Ok(Some(b"png".to_vec())));
        assert_eq!(net.get("http://x/b.png").await, Ok(None));
        assert_eq!(net.get("http://x/c.png").await, Err("HTTP 503".into()));
        assert_eq!(t.sent()[0].url, "http://x/a.png");
        assert_eq!(t.sent()[0].method, Method::Get);
    }

    #[tokio::test]
    async fn isolated_credentials_are_shared_with_the_model_client_but_not_other_runtimes() {
        let t = Arc::new(MemoryTransport::new(
            (0..4).map(|_| Ok(Canned::ok(br#"{"data":[{"id":"m"}]}"#))),
        ));
        let a = crate::Services::isolated(t.clone());
        let b = crate::Services::isolated(t.clone());
        let profile = local(api::endpoints::WireApi::Messages);
        a.keys.set(&profile.name, "first").unwrap();
        assert_eq!(a.llm.models(&profile).await.unwrap(), ["m"]);
        a.keys.set(&profile.name, "second").unwrap();
        assert_eq!(a.client.models(&profile).await.unwrap(), ["m"]);
        assert!(!b.keys.exists(&profile.name).unwrap());
        b.client.models(&profile).await.unwrap();
        a.keys.delete(&profile.name).unwrap();
        a.llm.models(&profile).await.unwrap();
        for (request, expected) in t
            .sent()
            .iter()
            .zip([Some("first"), Some("second"), None, None])
        {
            assert_eq!(
                request
                    .headers
                    .iter()
                    .find(|h| h.0 == "x-api-key")
                    .map(|h| h.1.as_str()),
                expected
            );
        }
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        assert!(!a.net.reachable(&url).await);
    }

    #[tokio::test]
    async fn setup_lists_with_the_typed_key_and_never_reuses_a_saved_key() {
        let t = Arc::new(MemoryTransport::new(
            (0..3).map(|_| Ok(Canned::ok(br#"{"data":[{"id":"m"}]}"#))),
        ));
        let mut port = test_models(llm::Llm::new(t.clone(), Retry::none()));
        let profile = local(api::endpoints::WireApi::Messages);
        port.client = port.client.with_keys(Arc::new(model::StaticKeys(vec![(
            profile.name.clone(),
            llm::Secret::new("saved"),
        )])));
        assert_eq!(
            port.models_for_setup(&profile, "typed").await.unwrap(),
            ["m"]
        );
        assert_eq!(port.models_for_setup(&profile, "").await.unwrap(), ["m"]);
        assert_eq!(port.models(&profile).await.unwrap(), ["m"]);
        let sent = t.sent();
        for (request, expected) in sent.iter().zip([Some("typed"), None, Some("saved")]) {
            assert!(request.url.ends_with("/v1/models"));
            assert_eq!(
                request
                    .headers
                    .iter()
                    .find(|h| h.0 == "x-api-key")
                    .map(|h| h.1.as_str()),
                expected
            );
        }
    }

    #[tokio::test]
    async fn the_model_list_and_speech_go_through_the_client() {
        let t = Arc::new(MemoryTransport::new([
            Ok(Canned::ok(br#"{"data":[{"id":"m1"},{"id":"m2"}]}"#)),
            Ok(Canned::ok(b"audio")),
            Ok(Canned::status(401, br#"{"error":{"message":"bad key"}}"#)),
        ]));
        let port = test_models(llm::Llm::new(t.clone(), Retry::none()));
        let profile = |wire| Profile {
            name: "no-such-profile-in-the-keychain".into(),
            base_url: "http://x/v1".into(),
            wire_api: wire,
            models: Vec::new(),
        };
        let chat = profile(api::endpoints::WireApi::Chat);
        assert_eq!(port.models(&chat).await.unwrap(), ["m1", "m2"]);
        let speech = port.speech(&chat, "tts", Some("v"), "hello").await.unwrap();
        assert_eq!(speech.bytes, b"audio");
        let body = String::from_utf8(t.sent()[1].body.clone()).unwrap();
        assert!(body.contains(r#""voice":"v""#) && body.contains(r#""input":"hello""#));
        let err = port.models(&chat).await.unwrap_err();
        assert!(matches!(err, ApiError::Endpoint { detail } if detail == "HTTP 401: bad key"));
        // No request is made for speech on the messages protocol.
        let messages = profile(api::endpoints::WireApi::Messages);
        let err = port.speech(&messages, "m", None, "hi").await.unwrap_err();
        assert!(matches!(err, ApiError::Endpoint { detail } if detail.contains("not supported")));
        assert_eq!(t.sent().len(), 3);
    }

    fn local(wire: api::endpoints::WireApi) -> Profile {
        Profile {
            name: "no-such-profile-in-the-keychain".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            wire_api: wire,
            models: Vec::new(),
        }
    }

    #[tokio::test]
    async fn the_endpoint_test_sends_one_small_request_and_shows_the_first_words() {
        let reply = r#"{"choices":[{"message":{"content":"ready\n  and   more words"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#;
        let t = Arc::new(MemoryTransport::new([Ok(Canned::ok(reply))]));
        let port = test_models(llm::Llm::new(t.clone(), Retry::default()));
        let got = port
            .probe(&local(api::endpoints::WireApi::Chat), "m")
            .await
            .unwrap();
        assert!(got.ok && got.failure.is_none());
        assert_eq!(got.reply, "ready and more words");
        let sent = t.sent();
        assert_eq!(sent.len(), 1);
        let body = String::from_utf8(sent[0].body.clone()).unwrap();
        assert!(body.contains(&format!(":{TEST_TOKENS}")), "{body}");
    }

    #[tokio::test]
    async fn the_endpoint_test_names_what_to_fix_and_does_not_retry() {
        let status = |code, body: &str| Ok(Canned::status(code, body));
        let t = Arc::new(MemoryTransport::new([
            status(401, r#"{"error":{"message":"bad key"}}"#),
            status(
                404,
                r#"{"error":{"message":"The model `x` does not exist"}}"#,
            ),
            status(404, "<html>not found</html>"),
            status(503, "down"),
            Err(llm::Error::Transport("operation timed out".into())),
            Err(llm::Error::Transport("error sending request".into())),
            status(200, "<html>welcome</html>"),
        ]));
        // Retries would use up the queue on the 503.
        let port = test_models(llm::Llm::new(t.clone(), Retry::default()));
        let profile = local(api::endpoints::WireApi::Chat);
        let mut classes = Vec::new();
        for _ in 0..7 {
            let got = port.probe(&profile, "m").await.unwrap();
            assert!(!got.ok && got.reply.is_empty());
            classes.push(got.failure.unwrap());
        }
        use TestFailure::*;
        assert_eq!(
            classes,
            [Key, Model, Address, Other, Timeout, Address, Address]
        );
        assert_eq!(t.sent().len(), 7);
    }

    #[tokio::test]
    async fn an_ipv6_loopback_without_a_port_or_key_can_be_probed() {
        let t = Arc::new(MemoryTransport::new([Ok(Canned::status(
            503,
            "unavailable",
        ))]));
        let port = test_models(llm::Llm::new(t.clone(), Retry::none()));
        let mut profile = local(api::endpoints::WireApi::Chat);
        profile.base_url = "https://[::1]/v1".into();
        let got = port.probe(&profile, "m").await.unwrap();
        assert_eq!(got.failure, Some(TestFailure::Other));
        assert_eq!(t.sent().len(), 1);
    }

    #[tokio::test]
    async fn the_endpoint_test_without_a_key_sends_nothing() {
        let t = Arc::new(MemoryTransport::new([]));
        let port = test_models(llm::Llm::new(t.clone(), Retry::none()));
        let mut remote = local(api::endpoints::WireApi::Chat);
        remote.base_url = "https://api.example.com/v1".into();
        let got = port.probe(&remote, "m").await.unwrap();
        assert_eq!(got.failure, Some(TestFailure::Key));
        assert!(t.sent().is_empty());
    }

    #[tokio::test]
    async fn an_empty_remote_key_stops_the_probe_before_transport() {
        let transport = Arc::new(MemoryTransport::default());
        let mut models = test_models(llm::Llm::new(transport.clone(), Retry::none()));
        let mut profile = local(api::endpoints::WireApi::Chat);
        profile.base_url = "https://example.invalid/v1".into();
        models.client = models.client.with_keys(Arc::new(model::StaticKeys(vec![(
            profile.name.clone(),
            llm::Secret::default(),
        )])));
        let result = models.probe(&profile, "model").await.unwrap();
        assert_eq!(result.failure, Some(TestFailure::Key));
        assert!(transport.sent().is_empty());
    }

    #[test]
    fn a_saved_network_becomes_the_transports_and_a_password_needs_its_user() {
        let setting = NetworkSetting {
            mode: NetworkMode::Manual,
            proxy: " socks5://10.0.0.2:1080 ".into(),
            username: "me".into(),
            no_proxy: " .corp ,localhost ".into(),
        };
        assert_eq!(
            network_of(&setting, Some("pw".into())),
            Network::Manual(Proxy {
                url: "socks5://10.0.0.2:1080".into(),
                username: Some("me".into()),
                password: Some("pw".into()),
                no_proxy: Some(".corp ,localhost,localhost,127.0.0.1,::1".into()),
            })
        );
        let anonymous = NetworkSetting {
            username: String::new(),
            ..setting.clone()
        };
        let Network::Manual(p) = network_of(&anonymous, Some("pw".into())) else {
            panic!("manual");
        };
        assert_eq!((p.username, p.password), (None, None));
        let direct = NetworkSetting {
            mode: NetworkMode::Direct,
            ..setting
        };
        assert_eq!(network_of(&direct, None), Network::Direct);
        assert_eq!(
            network_of(&NetworkSetting::default(), None),
            Network::System
        );
    }
}
