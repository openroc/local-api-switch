//! Connectivity test for an upstream.
//!
//! The probe answers one question: "would a request sent to this upstream
//! arrive at all, and would the credentials be accepted?". It reuses the very
//! same client and headers as the forwarder, so the answer describes the
//! configuration the user actually has, not a separate code path.
//!
//! The test itself is a plain `GET {base}/models`: the model list is the
//! cheapest OpenAI-compatible endpoint that still proves the host answers and
//! that the API key is accepted.

use crate::config::Upstream;
use crate::proxy::{upstream_headers, HClient};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{HeaderName, HeaderValue};
use hyper::Request;
use std::time::{Duration, Instant};

/// Longest excerpt of the response body that is kept for the tooltip.
const BODY_EXCERPT: usize = 400;
/// Upper limit for the probe timeout, even if the upstream allows more.
const MAX_TIMEOUT_SECS: u64 = 60;

/// How a probe ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeKind {
    /// The upstream answered with a success status: it is reachable and the
    /// credentials were accepted.
    Ok,
    /// The upstream refused the credentials (401 / 403).
    Unauthorized,
    /// The upstream answered, but there is no `/models` endpoint at that base
    /// URL (404). The host is alive, the path is wrong.
    NotFound,
    /// The upstream answered with some other error status.
    Other(u16),
    /// The upstream could not be reached at all (DNS, refused, TLS, timeout).
    Unreachable,
}

/// The result of one connectivity test.
#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    pub kind: ProbeKind,
    /// The HTTP status the upstream answered with, if it answered at all.
    pub status: Option<u16>,
    /// Round-trip time in milliseconds.
    pub latency_ms: u128,
    /// The transport error, if the request never made it to the upstream.
    pub error: Option<String>,
    /// The URL that was tested.
    pub url: String,
    /// A short excerpt of the response body.
    pub body: String,
    /// The model ids of the answer, when the tested endpoint is `/models`.
    ///
    /// Empty for every other answer: a connectivity test must not pretend to
    /// have seen models when it only saw an error page.
    pub models: Vec<String>,
}

impl ProbeOutcome {
    /// A failure that happened before any request was sent.
    pub fn failed(kind: ProbeKind, url: &str, error: String) -> Self {
        Self {
            kind,
            status: None,
            latency_ms: 0,
            error: Some(error),
            url: url.to_string(),
            body: String::new(),
            models: Vec::new(),
        }
    }
}

/// The URLs that are tried for an upstream, in order.
///
/// An OpenAI-compatible base URL usually ends in `/v1`, so the model list
/// lives at `{base}/models`. A base URL without `/v1` is tried at
/// `{base}/v1/models` first and at `{base}/models` afterwards.
pub fn probe_urls(upstream: &Upstream) -> Vec<String> {
    let base = upstream.base_prefix();
    if base.is_empty() {
        return Vec::new();
    }
    if base.ends_with("/v1") {
        vec![format!("{base}/models")]
    } else {
        vec![format!("{base}/v1/models"), format!("{base}/models")]
    }
}

/// Map an HTTP status onto the kind of result it means.
pub fn classify(status: u16) -> ProbeKind {
    match status {
        200..=299 => ProbeKind::Ok,
        401 | 403 => ProbeKind::Unauthorized,
        404 => ProbeKind::NotFound,
        other => ProbeKind::Other(other),
    }
}

/// Test the connectivity to an upstream.
pub async fn probe(client: &HClient, upstream: &Upstream) -> ProbeOutcome {
    let urls = probe_urls(upstream);
    let Some(first) = urls.first().cloned() else {
        return ProbeOutcome::failed(
            ProbeKind::Unreachable,
            "",
            crate::t!("Base URL 为空", "The Base URL is empty").into(),
        );
    };
    let base = upstream.base_prefix();
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return ProbeOutcome::failed(
            ProbeKind::Unreachable,
            &first,
            crate::t!(
                "Base URL 必须以 http:// 或 https:// 开头",
                "The Base URL must start with http:// or https://"
            )
            .into(),
        );
    }

    let timeout = Duration::from_secs(if upstream.timeout_secs == 0 {
        10
    } else {
        upstream.timeout_secs.min(MAX_TIMEOUT_SECS)
    });
    let headers = upstream_headers(upstream);

    let mut not_found: Option<ProbeOutcome> = None;
    for url in urls {
        let outcome = probe_once(client, &url, &headers, timeout).await;
        match outcome.kind {
            // A missing endpoint is only conclusive when no other candidate
            // answers: try the next URL before reporting "not found".
            ProbeKind::NotFound => {
                if not_found.is_none() {
                    not_found = Some(outcome);
                }
            }
            _ => return outcome,
        }
    }
    not_found.unwrap_or_else(|| {
        ProbeOutcome::failed(
            ProbeKind::NotFound,
            &first,
            crate::t!(
                "上游没有 /models 接口（404），请检查 Base URL 是否正确",
                "The upstream has no /models endpoint (404); check whether the Base URL is correct"
            )
            .into(),
        )
    })
}

/// One request against one URL.
async fn probe_once(
    client: &HClient,
    url: &str,
    headers: &[(HeaderName, HeaderValue)],
    timeout: Duration,
) -> ProbeOutcome {
    let mut builder = Request::builder().method("GET").uri(url);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let request = match builder.body(http_body_util::combinators::BoxBody::new(Full::new(
        Bytes::new(),
    ))) {
        Ok(req) => req,
        Err(e) => {
            return ProbeOutcome::failed(
                ProbeKind::Unreachable,
                url,
                crate::tf!("无法构造请求: {e}", "Cannot build the request: {e}"),
            );
        }
    };

    let started = Instant::now();
    let response = match tokio::time::timeout(timeout, client.request(request)).await {
        Ok(Ok(response)) => response,
        Ok(Err(e)) => {
            return ProbeOutcome {
                kind: ProbeKind::Unreachable,
                status: None,
                latency_ms: started.elapsed().as_millis(),
                error: Some(e.to_string()),
                url: url.to_string(),
                body: String::new(),
                models: Vec::new(),
            };
        }
        Err(_) => {
            return ProbeOutcome {
                kind: ProbeKind::Unreachable,
                status: None,
                latency_ms: started.elapsed().as_millis(),
                error: Some(crate::tf!(
                    "请求超时（{secs} 秒）",
                    "The request timed out after {secs} seconds",
                    secs = timeout.as_secs()
                )),
                url: url.to_string(),
                body: String::new(),
                models: Vec::new(),
            };
        }
    };

    let latency_ms = started.elapsed().as_millis();
    let status = response.status().as_u16();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default();
    let excerpt = String::from_utf8_lossy(&bytes[..bytes.len().min(BODY_EXCERPT)])
        .trim()
        .to_string();
    // The answer doubles as the model list of the settings window: only a
    // successful answer of a `/models` endpoint is turned into model ids.
    let models = if (200..300).contains(&status) && url.ends_with("/models") {
        parse_models(&bytes)
    } else {
        Vec::new()
    };
    ProbeOutcome {
        kind: classify(status),
        status: Some(status),
        latency_ms,
        error: None,
        url: url.to_string(),
        body: excerpt,
        models,
    }
}

/// Model ids of a `/models` answer.
///
/// The shape is the OpenAI list shape (`{"data":[{"id":"..."}]}`), read from
/// the same body that the excerpt came from, so the settings window shows what
/// the upstream really offers instead of a hand-written list. Ids that appear
/// twice are kept once, and the order of the upstream is kept.
fn parse_models(bytes: &[u8]) -> Vec<String> {
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let Some(items) = json.get("data").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() || out.iter().any(|m| m == id) {
            continue;
        }
        out.push(id.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Upstream;
    use crate::proxy::ProxyState;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A tiny HTTP server that answers every request with a fixed status and
    /// body. It is the counterpart of the probe: no real upstream is needed to
    /// prove that the probe reads the answer correctly.
    async fn serve_once(status_line: &'static str, body: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the test server must bind");
        let addr = listener.local_addr().expect("the test server must have an address");
        let handle = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            // Read the request head; the probe sends a plain GET.
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        });
        (format!("http://{addr}"), handle)
    }

    /// The very client the forwarder uses, built from a throwaway
    /// configuration: the probe must behave like a real request.
    fn client() -> HClient {
        let cfg = crate::config::Config {
            port: crate::config::DEFAULT_PORT,
            bind: crate::config::DEFAULT_BIND.into(),
            upstreams: Vec::new(),
            active_id: String::new(),
            auto_start: false,
            log_requests: false,
            language: crate::i18n::Lang::Zh.code().to_string(),
        };
        ProxyState::new(cfg)
            .expect("the proxy state must be constructible")
            .client
            .clone()
    }

    #[test]
    fn builds_the_model_urls_from_the_base_url() {
        let mut up = Upstream::new("a", "https://api.openai.com/v1");
        assert_eq!(
            probe_urls(&up),
            vec!["https://api.openai.com/v1/models".to_string()]
        );
        up.base_url = "http://127.0.0.1:4000".into();
        assert_eq!(
            probe_urls(&up),
            vec![
                "http://127.0.0.1:4000/v1/models".to_string(),
                "http://127.0.0.1:4000/models".to_string(),
            ]
        );
        up.base_url = "  ".into();
        assert!(probe_urls(&up).is_empty());
    }

    #[test]
    fn maps_the_status_onto_the_kind() {
        assert_eq!(classify(200), ProbeKind::Ok);
        assert_eq!(classify(204), ProbeKind::Ok);
        assert_eq!(classify(401), ProbeKind::Unauthorized);
        assert_eq!(classify(403), ProbeKind::Unauthorized);
        assert_eq!(classify(404), ProbeKind::NotFound);
        assert_eq!(classify(500), ProbeKind::Other(500));
    }

    #[tokio::test]
    async fn a_reachable_upstream_is_reported_as_ok() {
        let (base, server) = serve_once("200 OK", "{\"data\":[]}").await;
        let mut up = Upstream::new("ok", &format!("{base}/v1"));
        up.api_key = "sk-test".into();

        let outcome = probe(&client(), &up).await;
        let _ = server.await;

        assert_eq!(outcome.kind, ProbeKind::Ok, "outcome: {outcome:?}");
        assert_eq!(outcome.status, Some(200));
        assert!(outcome.error.is_none());
        assert!(outcome.url.ends_with("/v1/models"));
        assert!(outcome.body.contains("data"));
    }

    #[tokio::test]
    async fn rejected_credentials_are_reported_separately() {
        let (base, server) = serve_once("401 Unauthorized", "{\"error\":\"bad key\"}").await;
        let mut up = Upstream::new("unauthorized", &format!("{base}/v1"));
        up.api_key = "sk-wrong".into();

        let outcome = probe(&client(), &up).await;
        let _ = server.await;

        assert_eq!(outcome.kind, ProbeKind::Unauthorized, "outcome: {outcome:?}");
        assert_eq!(outcome.status, Some(401));
    }

    #[tokio::test]
    async fn a_missing_endpoint_is_reported_as_not_found() {
        let (base, server) = serve_once("404 Not Found", "not here").await;
        let up = Upstream::new("missing", &format!("{base}/v1"));

        let outcome = probe(&client(), &up).await;
        let _ = server.await;

        assert_eq!(outcome.kind, ProbeKind::NotFound, "outcome: {outcome:?}");
        assert_eq!(outcome.status, Some(404));
    }

    #[tokio::test]
    async fn a_dead_host_is_reported_as_unreachable() {
        // Port 1 on the loopback interface refuses the connection.
        let up = Upstream::new("dead", "http://127.0.0.1:1/v1");
        let outcome = probe(&client(), &up).await;
        assert_eq!(outcome.kind, ProbeKind::Unreachable, "outcome: {outcome:?}");
        assert!(outcome.error.is_some(), "the transport error must be shown");
    }

    #[tokio::test]
    async fn a_base_url_without_scheme_is_refused_before_any_request() {
        let up = Upstream::new("broken", "127.0.0.1:4000/v1");
        let outcome = probe(&client(), &up).await;
        assert_eq!(outcome.kind, ProbeKind::Unreachable, "outcome: {outcome:?}");
        assert!(
            outcome.error.as_deref().unwrap_or_default().contains("http"),
            "the error must explain the missing scheme: {outcome:?}"
        );
    }

    /// The model list is what the settings window shows: the ids of the
    /// `/models` answer, in the order of the upstream and without duplicates.
    #[test]
    fn the_model_ids_are_read_from_the_answer() {
        let body = r#"{"object":"list","data":[
            {"id":"gpt-4o","object":"model"},
            {"id":"  ","object":"model"},
            {"id":"gpt-4o-mini","object":"model"},
            {"id":"gpt-4o","object":"model"}
        ]}"#;
        assert_eq!(
            parse_models(body.as_bytes()),
            vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()]
        );
        // An error page or an unrelated body is not a model list.
        assert!(parse_models(b"not json").is_empty());
        assert!(parse_models(b"{\"error\":\"nope\"}").is_empty());
    }

    /// The connectivity test must hand the model list to the settings window.
    #[tokio::test]
    async fn the_probe_returns_the_models_of_the_upstream() {
        let body = "{\"data\":[{\"id\":\"alpha\"},{\"id\":\"beta\"}]}";
        let (base, server) = serve_once("200 OK", body).await;
        let up = Upstream::new("models", &format!("{base}/v1"));

        let outcome = probe(&client(), &up).await;
        let _ = server.await;

        assert_eq!(outcome.kind, ProbeKind::Ok, "outcome: {outcome:?}");
        assert_eq!(outcome.models, vec!["alpha".to_string(), "beta".to_string()]);
    }
}
