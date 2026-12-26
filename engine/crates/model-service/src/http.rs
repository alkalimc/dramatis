//! Shared HTTP transport with one direct client for local services.

use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use llm::transport::{HttpRequest, HttpResponse, Method, StreamResponse, Transport};
use llm::{Error, Result};

/// How connections leave this machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Network {
    /// No proxy, whatever the environment or the system settings say.
    Direct,
    /// What the system says: the proxy environment variables, and on macOS and Windows
    /// the proxy in the system settings.
    #[default]
    System,
    /// The proxy given here, for every address its exclusion list does not name.
    Manual(Proxy),
}

/// A proxy chosen by hand.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Proxy {
    /// `http://`, `https://`, `socks5://` or `socks5h://` and an address.
    pub url: String,
    pub username: Option<String>,
    /// Never printed.
    pub password: Option<String>,
    /// Comma-separated hosts, domains (`.corp`), addresses and networks that bypass the
    /// proxy, in the `NO_PROXY` notation.
    pub no_proxy: Option<String>,
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy")
            .field("url", &redact_proxy(&self.url))
            .field("username", &self.username.is_some())
            .field("password", &self.password.is_some())
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

/// A proxy address with any login in it hidden, for messages and logs.
fn redact_proxy(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
            match authority.rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://***@{host}{tail}"),
                None => url.to_owned(),
            }
        }
        None => url.to_owned(),
    }
}

/// Real HTTP over reqwest with the platform TLS stack.
#[derive(Clone)]
pub struct Http {
    /// Behind a lock so a change of network applies to every clone at once.
    client: Arc<RwLock<reqwest::Client>>,
    /// For addresses on this computer (a local model server). No proxy can reach this
    /// machine's loopback, and the system proxy's own exclusion list is not read, so these
    /// always go direct whatever the network choice.
    local: reqwest::Client,
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Http")
    }
}

/// The client for a network choice.
fn build(network: &Network) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        // Sites that serve public files (avatars) expect a client that names itself.
        .user_agent(concat!(
            "dramatis/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/alkalimc/dramatis)"
        ))
        .connect_timeout(Duration::from_secs(30))
        // Between chunks, not for the whole call: a thinking model can be silent for
        // minutes before its first byte.
        .read_timeout(Duration::from_secs(600));
    let builder = match network {
        // A client picks up the proxy environment variables on its own; asking for no
        // proxy is what turns that off.
        Network::Direct => builder.no_proxy(),
        Network::System => builder,
        Network::Manual(p) => {
            // The message never carries the address: it may hold a login.
            let bad = |_| Error::Invalid("the proxy address is not valid".into());
            let mut proxy = reqwest::Proxy::all(p.url.trim()).map_err(bad)?;
            if let Some(user) = p.username.as_deref().filter(|u| !u.is_empty()) {
                proxy = proxy.basic_auth(user, p.password.as_deref().unwrap_or_default());
            }
            proxy = proxy.no_proxy(
                p.no_proxy
                    .as_deref()
                    .and_then(reqwest::NoProxy::from_string),
            );
            // Adding a proxy also turns the system's off, so the exclusion list means
            // "go direct" and not "go to the system proxy".
            builder.proxy(proxy)
        }
    };
    builder
        .build()
        .map_err(|e| Error::Transport(e.without_url().to_string()))
}

impl Http {
    /// Follows the system's proxy settings.
    pub fn new() -> Result<Self> {
        Self::with_network(&Network::default())
    }

    pub(crate) fn with_network(network: &Network) -> Result<Self> {
        Ok(Self {
            client: Arc::new(RwLock::new(build(network)?)),
            local: build(&Network::Direct)?,
        })
    }

    pub(crate) fn set_network(&self, network: &Network) -> Result<()> {
        let next = build(network)?;
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    fn client(&self) -> reqwest::Client {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn start(&self, req: HttpRequest) -> Result<reqwest::Response> {
        let client = if is_loopback(&req.url) {
            self.local.clone()
        } else {
            self.client()
        };
        let mut b = match req.method {
            Method::Get => client.get(&req.url),
            Method::Post => client.post(&req.url).body(req.body),
        };
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        b.send()
            .await
            .map_err(|e| Error::Transport(e.without_url().to_string()))
    }
}

#[async_trait]
impl Transport for Http {
    async fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
        let resp = self.start(req).await?;
        let status = resp.status().as_u16();
        let retry_after = retry_after(&resp);
        let body = resp
            .bytes()
            .await
            .map_err(|e| Error::Transport(e.without_url().to_string()))?;
        Ok(HttpResponse {
            status,
            body: body.to_vec(),
            retry_after,
        })
    }

    async fn open(&self, req: HttpRequest) -> Result<StreamResponse> {
        let resp = self.start(req).await?;
        let status = resp.status().as_u16();
        let retry_after = retry_after(&resp);
        let chunks = futures::stream::unfold(resp, |mut resp| async move {
            match resp.chunk().await {
                Ok(Some(c)) => Some((Ok(c.to_vec()), resp)),
                Ok(None) => None,
                Err(e) => Some((Err(Error::Transport(e.without_url().to_string())), resp)),
            }
        })
        .boxed();
        Ok(StreamResponse {
            status,
            chunks,
            retry_after,
        })
    }
}

/// Parse the same HTTP(S) authority for proxy bypass and reachability.
/// Strip URL brackets before giving an IPv6 literal to the TCP resolver.
pub(crate) fn host_port(url: &str) -> Option<(String, u16)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']');
    Some((host.to_owned(), parsed.port_or_known_default()?))
}

pub(crate) fn is_loopback(url: &str) -> bool {
    let Some((host, _)) = host_port(url) else {
        return false;
    };
    let host = host.trim_end_matches('.');
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `Retry-After` in seconds. The date form is not read: the delay it would give is not
/// worth a date parser here.
fn retry_after(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A server on this machine that answers one request with `body` and sends back the
    /// request line it saw. Nothing leaves the loopback interface.
    async fn serve(body: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = conn.read(&mut buf).await.unwrap();
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            conn.write_all(reply.as_bytes()).await.unwrap();
            head
        });
        (port, seen)
    }

    fn get(url: String) -> HttpRequest {
        HttpRequest {
            method: Method::Get,
            url,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn manual(port: u16, no_proxy: Option<&str>) -> Network {
        Network::Manual(Proxy {
            url: format!("http://127.0.0.1:{port}"),
            username: Some("me".into()),
            password: Some("hunter2".into()),
            no_proxy: no_proxy.map(str::to_owned),
        })
    }

    #[tokio::test]
    async fn a_manual_proxy_receives_the_request_with_its_login() {
        let (port, seen) = serve("via proxy").await;
        let http = Http::with_network(&manual(port, None)).unwrap();
        // The host does not exist: only the proxy can have answered.
        let reply = http
            .send(get("http://models.invalid/v1/models".into()))
            .await
            .unwrap();
        assert_eq!(reply.body, b"via proxy");
        let head = seen.await.unwrap().to_lowercase();
        assert!(head.starts_with("get http://models.invalid/v1/models http/1.1"));
        // "me:hunter2" in base64.
        assert!(head.contains("proxy-authorization: basic bwu6ahvudgvymg=="));
    }

    #[tokio::test]
    async fn the_exclusion_list_goes_direct_and_not_to_the_system_proxy() {
        let (proxy, never) = serve("via proxy").await;
        let (target, seen) = serve("direct").await;
        let http = Http::with_network(&manual(proxy, Some("127.0.0.1"))).unwrap();
        let reply = http
            .send(get(format!("http://127.0.0.1:{target}/x")))
            .await
            .unwrap();
        assert_eq!(reply.body, b"direct");
        // Origin form: the target saw a request for itself, not one meant for a proxy.
        assert!(seen.await.unwrap().starts_with("GET /x HTTP/1.1"));
        never.abort();
    }

    #[tokio::test]
    async fn this_computer_goes_direct_even_through_a_proxy_with_no_exclusions() {
        let (proxy, never) = serve("via proxy").await;
        let (target, seen) = serve("direct").await;
        let http = Http::with_network(&manual(proxy, None)).unwrap();
        let reply = http
            .send(get(format!("http://127.0.0.1:{target}/v1/chat")))
            .await
            .unwrap();
        assert_eq!(reply.body, b"direct");
        assert!(seen.await.unwrap().starts_with("GET /v1/chat HTTP/1.1"));
        never.abort();
    }

    #[test]
    fn probe_parses_default_and_explicit_ports_for_both_ip_families() {
        for (url, host, port) in [
            ("http://[::1]/v1", "::1", 80),
            ("https://[2001:db8::2]", "2001:db8::2", 443),
            ("http://[::1]:8080?x=1", "::1", 8080),
            ("HTTP://LOCALHOST:123/test", "localhost", 123),
            ("https://user:pw@EXAMPLE.NET/v1", "example.net", 443),
        ] {
            assert_eq!(host_port(url), Some((host.into(), port)), "{url}");
        }
        for bad in [
            "http://[::1",
            "https://host:99999",
            "ftp://host",
            "not a url",
        ] {
            assert!(host_port(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn loopback_addresses_are_recognised() {
        for url in [
            "http://localhost:8083/v1",
            "http://LOCALHOST./v1",
            "http://api.localhost/v1",
            "http://127.0.0.1:1/",
            "http://127.8.9.10/",
            "http://[::1]:8083/v1",
        ] {
            assert!(is_loopback(url), "{url}");
        }
        for url in [
            "https://api.example.com/v1",
            "http://localhost.example.com/",
            "http://10.0.0.1/",
            "http://[::2]/",
            "not a url",
        ] {
            assert!(!is_loopback(url), "{url}");
        }
    }

    #[tokio::test]
    async fn a_change_of_network_applies_to_clones_already_made() {
        let (port, seen) = serve("via proxy").await;
        let http = Http::with_network(&Network::Direct).unwrap();
        let clone = http.clone();
        http.set_network(&manual(port, None)).unwrap();
        let reply = clone
            .send(get("http://models.invalid/".into()))
            .await
            .unwrap();
        assert_eq!(reply.body, b"via proxy");
        seen.await.unwrap();
    }

    #[test]
    fn a_bad_proxy_is_refused_without_repeating_its_address() {
        let bad = Network::Manual(Proxy {
            url: "not a url with secret".into(),
            username: None,
            password: None,
            no_proxy: None,
        });
        let e = Http::with_network(&bad).unwrap_err().to_string();
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn logins_are_hidden_when_a_proxy_is_printed() {
        assert_eq!(
            redact_proxy("http://me:hunter2@proxy.example:8080/path"),
            "http://***@proxy.example:8080/path"
        );
        assert_eq!(
            redact_proxy("socks5://10.0.0.1:1080"),
            "socks5://10.0.0.1:1080"
        );
        let shown = format!("{:?}", manual(1, None));
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
