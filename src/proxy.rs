use crate::config::{Config, Upstream};
use anyhow::Result;
use bytes::Bytes;
use futures_util::FutureExt;
use http_body_util::{combinators::BoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{
    HeaderName, HeaderValue, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, ACCESS_CONTROL_REQUEST_HEADERS,
    ACCESS_CONTROL_REQUEST_METHOD, CONTENT_LENGTH, CONTENT_TYPE,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use parking_lot::RwLock;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;

/// Largest body we are willing to buffer in memory (only needed when a model
/// alias rewrite is required, i.e. the body has to be parsed as JSON).
const MAX_BUFFERED_BODY: usize = 64 * 1024 * 1024;
/// Rotate the request log once it grows beyond this size.
const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

/// The HTTP client used for every outgoing request.
///
/// It is public so that the connectivity probe talks to the upstream exactly
/// the way the forwarder does.
pub type HClient = Client<
    hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    BoxBody<Bytes, Infallible>,
>;
type RespBody = BoxBody<Bytes, Infallible>;

/// Runtime state of the listener, surfaced in the GUI.
#[derive(Debug, Clone, Default)]
pub struct ProxyStatus {
    pub bound: Option<SocketAddr>,
    pub error: Option<String>,
}

pub struct ProxyState {
    pub config: RwLock<Config>,
    pub client: HClient,
    pub status: RwLock<ProxyStatus>,
    /// Bumped on every config change so the listener can rebind.
    version_tx: watch::Sender<u64>,
}

impl ProxyState {
    pub fn new(config: Config) -> Result<Arc<Self>> {
        let https = HttpsConnectorBuilder::new()
            .with_native_roots()?
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .build(https);
        let (version_tx, _) = watch::channel(0);
        Ok(Arc::new(Self {
            config: RwLock::new(config),
            client,
            status: RwLock::new(ProxyStatus::default()),
            version_tx,
        }))
    }

    /// Notify the listener that the configuration changed.
    pub fn bump_version(&self) {
        self.version_tx.send_modify(|v| *v = v.wrapping_add(1));
    }
}

pub async fn serve(state: Arc<ProxyState>, mut shutdown: watch::Receiver<bool>) -> Result<()> {
    let mut version_rx = state.version_tx.subscribe();
    let mut listener: Option<Arc<TcpListener>> = None;
    // The address the listener is currently bound to, as text, so a hostname
    // can be compared as well as an IP.
    let mut bound_key: Option<String> = None;
    let mut bound_socket: Option<SocketAddr> = None;

    loop {
        if *shutdown.borrow() {
            break;
        }
        // The address and the port come from the configuration, so the user can
        // move the listener in the settings window. The default keeps the proxy
        // on the loopback interface: it injects upstream keys without asking
        // the caller for a credential.
        let (host, port) = {
            let cfg = state.config.read();
            (cfg.bind_address(), cfg.port)
        };
        let addr = format!("{host}:{port}");

        if bound_key.as_deref() != Some(addr.as_str()) {
            match TcpListener::bind(addr.as_str()).await {
                Ok(l) => {
                    let local = l
                        .local_addr()
                        .ok()
                        .or_else(|| addr.parse::<SocketAddr>().ok())
                        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], port)));
                    crate::config::log_line(&crate::tf!("[local-api-switch] 监听 http://{addr}", "[local-api-switch] listening on http://{addr}"));
                    if !is_loopback(&host) {
                        crate::config::log_line(&crate::tf!(
                            "[local-api-switch] 警告：监听地址 {host} 不是回环地址，同一网络内的其他机器也能访问到会注入鉴权头的转发层",
                            "[local-api-switch] Warning: the listen address {host} is not a loopback address, so other machines on the same network can reach the forwarder that injects the API key"
                        ));
                    }
                    listener = Some(Arc::new(l));
                    bound_key = Some(addr.clone());
                    bound_socket = Some(local);
                    {
                        let mut st = state.status.write();
                        st.bound = Some(local);
                        st.error = None;
                    }
                }
                Err(e) => {
                    let msg = crate::tf!("无法监听 {addr}（端口可能被占用）: {e}", "Cannot listen on {addr} (the port may be in use): {e}");
                    crate::config::log_line(&format!("[local-api-switch] {msg}"));
                    {
                        let mut st = state.status.write();
                        // The previous listener keeps serving until the new one
                        // binds, so a busy port does not take the proxy down.
                        st.bound = bound_socket;
                        st.error = Some(msg);
                    }
                    // Retry later: the user may free the port or change it in the GUI.
                    tokio::select! {
                        _ = shutdown.changed() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                    }
                    continue;
                }
            }
        }

        let listener = listener.clone().expect("listener bound");
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            _ = version_rx.changed() => {
                // Configuration changed: re-evaluate the listen address.
                continue;
            }
            accept = listener.accept() => {
                let (stream, _peer) = match accept { Ok(v) => v, Err(_) => continue };
                let state = state.clone();
                tokio::spawn(async move {
                    // One malformed request must never take the whole proxy down.
                    let result = AssertUnwindSafe(async {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let state = state.clone();
                            async move { Ok::<_, Infallible>(handle(req, state).await) }
                        });
                        let _ = http1::Builder::new()
                            .keep_alive(true)
                            .serve_connection(io, svc)
                            .await;
                    })
                    .catch_unwind()
                    .await;
                    if result.is_err() {
                        crate::config::log_line(crate::t!("[local-api-switch] 连接处理异常已隔离", "[local-api-switch] an error while handling a connection was isolated"));
                    }
                });
            }
        }
    }
    Ok(())
}

fn log_request(state: &ProxyState, line: &str) {
    if !state.config.read().log_requests {
        return;
    }
    if let Ok(path) = crate::config::log_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Keep the log bounded: rotate once it grows too large.
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > MAX_LOG_BYTES {
                let _ = std::fs::rename(&path, path.with_extension("log.1"));
            }
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}", line);
        }
    }
}

/// Is the listen address a loopback address?
///
/// Anything else exposes the forwarder (and the API keys it injects) to the
/// network, so the user gets a warning in the log.
pub fn is_loopback(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" {
        return true;
    }
    h.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// Headers that must not be forwarded between the two hops.
const HOP_BY_HOP: &[&str] = &[
    "connection", "keep-alive", "proxy-authenticate", "proxy-authorization",
    "te", "trailer", "transfer-encoding", "upgrade",
];

/// Headers that belong to the browser's own conversation with the forwarder
/// and must not travel to the upstream.
const CLIENT_ONLY: &[&str] = &[
    "origin", "access-control-request-method", "access-control-request-headers",
];

/// Methods a browser page may use against the forwarder.
const CORS_ALLOW_METHODS: &str = "GET, POST, PUT, PATCH, DELETE, OPTIONS";
/// How long the browser may remember the answer of the preflight.
const CORS_MAX_AGE: &str = "86400";

/// Is this the browser's question "may my page talk to you"?
///
/// A browser sends such a request before every call that carries headers like
/// `Content-Type: application/json`. The question belongs to the forwarder:
/// forwarded to the upstream it would be answered with 405 by most gateways,
/// and the browser would then refuse the real request.
fn is_preflight(method: &Method, headers: &hyper::HeaderMap) -> bool {
    *method == Method::OPTIONS && headers.contains_key(ACCESS_CONTROL_REQUEST_METHOD)
}

/// The permission for the browser: any page may use the local forwarder.
///
/// The forwarder only listens on the loopback address and injects the
/// credentials of the upstream, so a page in the browser of the user is the
/// intended client - a native app does not ask at all.
fn cors_headers(headers: &hyper::HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    let mut out: Vec<(HeaderName, HeaderValue)> = Vec::new();
    out.push((ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*")));
    out.push((ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static(CORS_ALLOW_METHODS)));
    // The headers the browser wants to send are the ones it announced.
    let requested = headers
        .get(ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("content-type, authorization");
    if let Ok(v) = HeaderValue::from_str(requested) {
        out.push((ACCESS_CONTROL_ALLOW_HEADERS, v));
    }
    out.push((ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static(CORS_MAX_AGE)));
    out
}

/// Put the permission on an answer that was built by the forwarder itself.
fn with_cors(mut resp: Response<RespBody>) -> Response<RespBody> {
    // The answer of the upstream carries the rules of the upstream, not the
    // ones of the forwarder: the page talks to the forwarder, so the
    // permission is replaced by ours.
    resp.headers_mut()
        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    resp
}

fn json_body(status: StatusCode, code: &str, msg: &str) -> Response<RespBody> {
    let payload = serde_json::json!({ "error": { "message": msg, "type": code } });
    let bytes = Bytes::from(payload.to_string());
    let resp = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header(CONTENT_LENGTH, bytes.len())
        .body(Full::new(bytes).map_err(|never| match never {}).boxed())
        .unwrap();
    with_cors(resp)
}

async fn handle(req: Request<Incoming>, state: Arc<ProxyState>) -> Response<RespBody> {
    let started = std::time::Instant::now();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let method = req.method().clone();

    // The browser asks first whether its page may talk to the forwarder. That
    // question is answered here and never forwarded: an upstream that answers
    // a preflight with 405 makes the browser refuse the real request.
    if is_preflight(req.method(), req.headers()) {
        let mut builder = Response::builder().status(StatusCode::NO_CONTENT);
        for (name, value) in cors_headers(req.headers()) {
            builder = builder.header(name, value);
        }
        let resp = builder
            .body(Full::new(Bytes::new()).map_err(|never| match never {}).boxed())
            .unwrap();
        log_request(&state, &format!("{method} {path} -> 204 (browser preflight)"));
        return resp;
    }

    if path == "/health" || path == "/_health" {
        let (active, listen) = {
            let cfg = state.config.read();
            (
                cfg.active().map(|u| u.name.clone()).unwrap_or_default(),
                cfg.listen_addr(),
            )
        };
        let payload = serde_json::json!({ "status": "ok", "active": active, "listen": listen });
        let bytes = Bytes::from(payload.to_string());
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header(CONTENT_LENGTH, bytes.len())
            .body(Full::new(bytes).map_err(|never| match never {}).boxed())
            .unwrap();
        return with_cors(resp);
    }

    // Snapshot active upstream once per request: switching never disturbs in-flight requests.
    let upstream = {
        let cfg = state.config.read();
        match cfg.active().cloned() {
            Some(u) => u,
            None => {
                return json_body(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "no_upstream",
                    crate::t!("没有可用的上游，请在托盘配置并选择一个上游", "No usable upstream: configure one in the tray and select it"),
                );
            }
        }
    };

    let target = match build_target(&upstream, &path, &query) {
        Ok(v) => v,
        Err(msg) => return json_body(StatusCode::BAD_REQUEST, "invalid_target", &msg),
    };

    // Collect the client's headers: they must reach the upstream, otherwise
    // Content-Type / Accept / custom headers silently disappear.
    let client_headers: Vec<(HeaderName, HeaderValue)> = req
        .headers()
        .iter()
        .filter(|(name, _)| {
            let n = name.as_str();
            !HOP_BY_HOP.contains(&n)
                && !CLIENT_ONLY.contains(&n)
                && n != "host"
                && n != CONTENT_LENGTH.as_str()
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let client_content_length: Option<u64> = req
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok());
    let is_json = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().contains("json"))
        .unwrap_or(false);

    // A model alias can only be rewritten when the payload is JSON.
    let needs_rewrite = !upstream.model_map.is_empty() && is_json;

    let (body, body_len, streamed): (RespBody, usize, bool) = if needs_rewrite {
        let collected = match Limited::new(req.into_body(), MAX_BUFFERED_BODY)
            .collect()
            .await
        {
            Ok(b) => b.to_bytes(),
            Err(_) => {
                return json_body(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "body_too_large",
                    crate::t!("请求体过大，无法在内存中改写模型名", "The request body is too large to rewrite the model name in memory"),
                );
            }
        };
        let rewritten = rewrite_model(&collected, &upstream.model_map);
        // The rewritten body can differ in length from the original one, so the
        // Content-Length must be derived from the bytes actually sent.
        let len = rewritten.len();
        (
            Full::new(rewritten).map_err(|never| match never {}).boxed(),
            len,
            false,
        )
    } else {
        // Stream the body through untouched: no memory blow-up on large uploads.
        let len = client_content_length.unwrap_or(0) as usize;
        let body = StreamBody::new(streaming_frames(req.into_body())).boxed();
        (body, len, true)
    };

    let mut out = Request::builder().method(method.clone()).uri(target);
    let up_headers = upstream_headers(&upstream);
    for (name, value) in client_headers {
        // Headers coming from the upstream configuration win over the client's.
        if up_headers.iter().any(|(n, _)| n == &name) {
            continue;
        }
        out = out.header(name, value);
    }
    for (name, value) in up_headers {
        out = out.header(name, value);
    }
    if !streamed {
        if let Ok(v) = HeaderValue::from_str(&body_len.to_string()) {
            out = out.header(CONTENT_LENGTH, v);
        }
    } else if let Some(len) = client_content_length {
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            out = out.header(CONTENT_LENGTH, v);
        }
    }
    let out = match out.body(body) {
        Ok(v) => v,
        Err(e) => return json_body(StatusCode::BAD_REQUEST, "build_failed", &crate::tf!("构造上游请求失败: {e}", "Cannot build the upstream request: {e}")),
    };

    let timeout = if upstream.timeout_secs > 0 {
        Some(std::time::Duration::from_secs(upstream.timeout_secs))
    } else {
        None
    };
    let call = async {
        let resp = state.client.request(out).await.map_err(|e| crate::tf!("连接上游失败: {e}", "Cannot reach the upstream: {e}"))?;
        let status = resp.status();
        let is_sse = resp.headers().get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase().contains("text/event-stream"))
            .unwrap_or(false);

        let mut builder = Response::builder().status(status);
        for (name, value) in resp.headers() {
            if HOP_BY_HOP.contains(&name.as_str()) || name == CONTENT_LENGTH {
                continue;
            }
            builder = builder.header(name.clone(), value.clone());
        }
        let upstream_body = resp.into_body();
        if is_sse {
            // Stream chunks straight through; dropping the body cancels the upstream request.
            let stream = streaming_frames(upstream_body);
            builder
                .body(StreamBody::new(stream).boxed())
                .map_err(|e| e.to_string())
        } else {
            let bytes = upstream_body.collect().await
                .map_err(|e| crate::tf!("读取上游响应失败: {e}", "Cannot read the upstream response: {e}"))?.to_bytes();
            let bytes = if status.is_success() {
                rewrite_response(&bytes, &upstream.model_map, response_path(&path))
            } else {
                bytes
            };
            builder = builder.header(CONTENT_LENGTH, bytes.len());
            builder
                .body(Full::new(bytes).map_err(|never| match never {}).boxed())
                .map_err(|e| e.to_string())
        }
    };

    let result = match timeout {
        Some(d) => match tokio::time::timeout(d, call).await {
            Ok(r) => r,
            Err(_) => Err(crate::tf!("上游超时（{}s）", "The upstream timed out ({}s)", d.as_secs())),
        },
        None => call.await,
    };

    let resp = match result {
        Ok(r) => r,
        Err(msg) => {
            log_request(&state, &format!("{} {} {} -> 502 ({}) [{:.2}s]", method, path, upstream.name, msg, started.elapsed().as_secs_f64()));
            return json_body(StatusCode::BAD_GATEWAY, "upstream_error", &msg);
        }
    };
    let status = resp.status();
    log_request(&state, &format!("{} {} {} -> {} ({}B) [{:.2}s]", method, path, upstream.name, status, body_len, started.elapsed().as_secs_f64()));
    with_cors(resp)
}

fn response_path(path: &str) -> &str {
    path
}

/// Headers contributed by the upstream configuration: static headers plus the
/// injected API key. They override the client's values for the same name.
pub(crate) fn upstream_headers(upstream: &Upstream) -> Vec<(HeaderName, HeaderValue)> {
    let mut out: Vec<(HeaderName, HeaderValue)> = Vec::new();
    for (k, v) in &upstream.headers {
        if HOP_BY_HOP.contains(&k.to_ascii_lowercase().as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (HeaderName::try_from(k.as_str()), HeaderValue::from_str(v)) {
            out.push((name, val));
        }
    }
    let key = upstream.api_key.as_str();
    if key.starts_with("enc:") {
        // The key could not be decrypted when the config was loaded: sending the
        // ciphertext would be worse than sending nothing.
        crate::config::log_line(&crate::tf!(
            "[local-api-switch] 上游 {} 的 API Key 仍处于加密状态（解密失败），未注入鉴权头",
            "[local-api-switch] The API key of upstream {} is still encrypted (decryption failed); no auth header is injected",
            upstream.name
        ));
    } else if !key.is_empty() {
        let header = if upstream.auth_header.trim().is_empty() {
            "Authorization"
        } else {
            &upstream.auth_header
        };
        let value = format!("{}{}", upstream.auth_prefix, key);
        if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(header.as_bytes()), HeaderValue::from_str(&value)) {
            out.retain(|(n, _)| n != &name);
            out.push((name, val));
        }
    }
    out
}

fn build_target(upstream: &Upstream, path: &str, query: &str) -> std::result::Result<Uri, String> {
    let prefix = upstream.base_prefix();
    if !prefix.starts_with("http://") && !prefix.starts_with("https://") {
        return Err(crate::t!("上游 base_url 必须以 http:// 或 https:// 开头", "The upstream base_url must start with http:// or https://").into());
    }
    // Clients commonly call http://127.0.0.1:6688/v1/chat/completions.
    // If the upstream base already ends with /v1, strip the leading /v1 to avoid /v1/v1/...
    let base_has_v1 = prefix.ends_with("/v1");
    let rest = if base_has_v1 {
        if path == "/v1" {
            ""
        } else {
            path.strip_prefix("/v1/").unwrap_or(path.trim_start_matches('/'))
        }
    } else {
        path.trim_start_matches('/')
    };
    let mut url = if rest.is_empty() { prefix } else { format!("{}/{}", prefix, rest) };
    if !query.is_empty() {
        url.push('?');
        url.push_str(query);
    }
    Uri::try_from(&url).map_err(|e| crate::tf!("无效上游 URL: {e}", "Invalid upstream URL: {e}"))
}

fn rewrite_model(body: &[u8], map: &std::collections::HashMap<String, String>) -> Bytes {
    let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Bytes::copy_from_slice(body);
    };
    if let Some(obj) = json.as_object_mut() {
        if let Some(model) = obj.get("model").and_then(|v| v.as_str()) {
            if let Some(replacement) = map.get(model) {
                obj.insert("model".into(), serde_json::Value::String(replacement.clone()));
                return Bytes::from(serde_json::to_vec(&json).unwrap_or_else(|_| body.to_vec()));
            }
        }
    }
    Bytes::copy_from_slice(body)
}

/// Rewrite the upstream's real model name back to the alias the client knows.
/// `path` decides which shape is handled:
///  - `/v1/models` responses list models under `data[].id`
///  - chat/embedding responses carry a single `model` field
fn rewrite_response(body: &[u8], map: &std::collections::HashMap<String, String>, path: &str) -> Bytes {
    if map.is_empty() {
        return Bytes::copy_from_slice(body);
    }
    let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Bytes::copy_from_slice(body);
    };
    // real model name -> alias. Only unambiguous mappings are applied.
    let mut rev: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut ambiguous: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (alias, real) in map.iter() {
        if rev.insert(real.as_str(), alias.as_str()).is_some() {
            ambiguous.insert(real.as_str());
        }
    }
    for real in &ambiguous {
        rev.remove(real);
    }

    if path.ends_with("/models") {
        if let Some(items) = json.get_mut("data").and_then(|v| v.as_array_mut()) {
            for item in items.iter_mut() {
                if let Some(obj) = item.as_object_mut() {
                    if let Some(id) = obj.get("id").and_then(|v| v.as_str()) {
                        if let Some(alias) = rev.get(id) {
                            obj.insert("id".into(), serde_json::Value::String((*alias).to_string()));
                        }
                    }
                }
            }
        }
        return Bytes::from(serde_json::to_vec(&json).unwrap_or_else(|_| body.to_vec()));
    }

    match &mut json {
        serde_json::Value::Object(obj) => {
            if let Some(model) = obj.get("model").and_then(|v| v.as_str()) {
                if let Some(alias) = rev.get(model) {
                    obj.insert("model".into(), serde_json::Value::String((*alias).to_string()));
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                if let Some(obj) = item.as_object_mut() {
                    if let Some(model) = obj.get("model").and_then(|v| v.as_str()) {
                        if let Some(alias) = rev.get(model) {
                            obj.insert("model".into(), serde_json::Value::String((*alias).to_string()));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Bytes::from(serde_json::to_vec(&json).unwrap_or_else(|_| body.to_vec()))
}

fn streaming_frames(
    body: Incoming,
) -> impl futures_util::Stream<Item = std::result::Result<Frame<Bytes>, Infallible>> {
    futures_util::stream::unfold(body, |mut body| async move {
        loop {
            match http_body_util::BodyExt::frame(&mut body).await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Some((Ok(Frame::data(data)), body));
                    }
                }
                _ => return None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only loopback addresses may be used without a warning.
    #[test]
    fn detects_loopback_addresses() {
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("127.0.0.53"));
        assert!(is_loopback("localhost"));
        assert!(is_loopback("LOCALHOST"));
        assert!(is_loopback("::1"));
        assert!(is_loopback("[::1]"));
        assert!(!is_loopback("0.0.0.0"));
        assert!(!is_loopback("192.168.3.14"));
        assert!(!is_loopback("example.local"));
    }

    /// The browser asks before it talks: the forwarder has to answer that
    /// question itself.
    ///
    /// Bug report: "cannot connect to the API" from a page in the browser.
    /// The preflight was forwarded to the upstream, which answered it with 405
    /// (most gateways do), and the browser refused the real request after it.
    #[test]
    fn a_browser_preflight_is_answered_by_the_forwarder() {
        let mut headers = hyper::HeaderMap::new();
        headers.insert("origin", HeaderValue::from_static("http://localhost:5173"));
        headers.insert(ACCESS_CONTROL_REQUEST_METHOD, HeaderValue::from_static("POST"));
        headers.insert(
            ACCESS_CONTROL_REQUEST_HEADERS,
            HeaderValue::from_static("content-type, authorization"),
        );
        assert!(
            is_preflight(&Method::OPTIONS, &headers),
            "a preflight must be recognized"
        );
        assert!(
            !is_preflight(&Method::POST, &headers),
            "a normal request is not a preflight"
        );

        let cors = cors_headers(&headers);
        let find = |name: HeaderName| {
            cors.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_str().unwrap_or_default().to_string())
        };
        assert_eq!(
            find(ACCESS_CONTROL_ALLOW_ORIGIN).as_deref(),
            Some("*"),
            "any page may use the local forwarder"
        );
        assert!(
            find(ACCESS_CONTROL_ALLOW_METHODS)
                .unwrap_or_default()
                .contains("POST"),
            "the methods must include POST"
        );
        assert_eq!(
            find(ACCESS_CONTROL_ALLOW_HEADERS).as_deref(),
            Some("content-type, authorization"),
            "the headers the page announced must be allowed"
        );
    }

    /// Every answer of the forwarder has to carry the permission, otherwise the
    /// browser hides the answer of the upstream - even a successful one.
    #[test]
    fn every_answer_carries_the_permission_for_the_browser() {
        let resp = json_body(StatusCode::BAD_GATEWAY, "upstream_error", "boom");
        assert_eq!(
            resp.headers()
                .get(ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*"),
            "an error answer must be readable by the page as well"
        );

        // The rules of the upstream are replaced by ours.
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header(ACCESS_CONTROL_ALLOW_ORIGIN, "https://upstream.example")
            .body(Full::new(Bytes::from_static(b"{}")).map_err(|never| match never {}).boxed())
            .unwrap();
        let resp = with_cors(resp);
        assert_eq!(
            resp.headers()
                .get(ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*"),
            "the permission of the upstream must not survive"
        );
    }

    /// Changing the port in the configuration must move the listener.
    #[tokio::test]
    async fn rebinds_when_the_listen_address_changes() {
        let mut cfg = crate::config::Config::default();
        cfg.port = 18771;
        cfg.bind = "127.0.0.1".into();
        cfg.upstreams.clear();
        let state = ProxyState::new(cfg).expect("proxy state");
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = tokio::spawn(serve(state.clone(), shutdown_rx));

        for _ in 0..60 {
            if state.status.read().bound.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(
            state.status.read().bound.map(|a| a.port()),
            Some(18771),
            "the proxy must listen on the configured port"
        );

        {
            let mut guard = state.config.write();
            guard.port = 18772;
        }
        state.bump_version();
        for _ in 0..60 {
            if state.status.read().bound.map(|a| a.port()) == Some(18772) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(
            state.status.read().bound.map(|a| a.port()),
            Some(18772),
            "the proxy must move to the new port"
        );

        let _ = shutdown_tx.send(true);
        let _ = handle.await;
    }
}
