use crate::config::{decrypt_if_enc, Config, Upstream};
use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use parking_lot::RwLock;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;

type HClient = Client<hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>, BoxBody<Bytes, Infallible>>;
type RespBody = BoxBody<Bytes, Infallible>;

fn text_body(status: StatusCode, msg: impl Into<String>) -> Response<RespBody> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Full::new(Bytes::from(msg.into())).map_err(|never| match never {}).boxed())
        .unwrap()
}

pub struct ProxyState {
    pub config: RwLock<Config>,
    pub client: HClient,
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
            .build(https);
        Ok(Arc::new(Self { config: RwLock::new(config), client }))
    }
}

pub async fn serve(state: Arc<ProxyState>, mut shutdown: watch::Receiver<bool>) -> Result<()> {
    let (bind, port) = {
        let cfg = state.config.read();
        (cfg.bind.clone(), cfg.port)
    };
    let addr: SocketAddr = format!("{bind}:{port}").parse()
        .with_context(|| format!("无效监听地址 {bind}:{port}"))?;
    let listener = TcpListener::bind(addr).await
        .with_context(|| format!("无法监听 {addr}（端口可能被占用）"))?;
    eprintln!("[local-api-switch] 监听 http://{addr}");

    loop {
        tokio::select! {
            _ = shutdown.changed() => { break; }
            accept = listener.accept() => {
                let (stream, _peer) = match accept { Ok(v) => v, Err(_) => continue };
                let state = state.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req| {
                        let state = state.clone();
                        async move { Ok::<_, Infallible>(handle(req, state).await) }
                    });
                    let _ = http1::Builder::new()
                        .keep_alive(true)
                        .serve_connection(io, svc)
                        .await;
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
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}", line);
        }
    }
}

const HOP_BY_HOP: &[&str] = &[
    "connection", "keep-alive", "proxy-authenticate", "proxy-authorization",
    "te", "trailer", "transfer-encoding", "upgrade", "host", "content-length",
];

async fn handle(req: Request<Incoming>, state: Arc<ProxyState>) -> Response<RespBody> {
    let started = std::time::Instant::now();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let method = req.method().clone();

    if path == "/health" || path == "/_health" {
        let active = state.config.read().active().map(|u| u.name.clone()).unwrap_or_default();
        let escaped = active.replace('\\', "\\\\").replace('"', "\\\"");
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .body(Full::new(Bytes::from(format!(r#"{{"status":"ok","active":"{escaped}"}}"#)))
                .map_err(|never| match never {}).boxed())
            .unwrap();
    }

    // Snapshot active upstream once per request: switching never disturbs in-flight requests.
    let upstream = {
        let cfg = state.config.read();
        match cfg.active().cloned() {
            Some(u) => u,
            None => return text_body(StatusCode::SERVICE_UNAVAILABLE, "没有可用的上游，请在托盘配置并选择一个上游"),
        }
    };

    let target = match build_target(&upstream, &path, &query) {
        Ok(v) => v,
        Err(msg) => return text_body(StatusCode::BAD_REQUEST, msg),
    };

    let body = match req.into_body().collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return text_body(StatusCode::BAD_REQUEST, "读取请求体失败"),
    };
    let body_len = body.len();
    let body = if !upstream.model_map.is_empty() && body_len > 0 {
        rewrite_model(&body, &upstream.model_map)
    } else {
        body
    };

    let mut out = Request::builder().method(method.clone()).uri(target);
    for (name, value) in req_headers_for(&upstream, body.len()) {
        out = out.header(name, value);
    }
    let out = match out.body(Full::new(body).map_err(|never| match never {}).boxed()) {
        Ok(v) => v,
        Err(e) => return text_body(StatusCode::BAD_REQUEST, format!("构造上游请求失败: {e}")),
    };

    let timeout = if upstream.timeout_secs > 0 {
        Some(std::time::Duration::from_secs(upstream.timeout_secs))
    } else {
        None
    };
    let call = async {
        let resp = state.client.request(out).await.map_err(|e| format!("连接上游失败: {e}"))?;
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
            let stream = streaming_frames(upstream_body);
            Ok(builder.body(StreamBody::new(stream).boxed()).map_err(|e| e.to_string())?)
        } else {
            let bytes = upstream_body.collect().await
                .map_err(|e| format!("读取上游响应失败: {e}"))?.to_bytes();
            let bytes = if status.is_success() && !upstream.model_map.is_empty() {
                rewrite_response_model(&bytes, &upstream.model_map)
            } else { bytes };
            builder = builder.header(CONTENT_LENGTH, bytes.len());
            Ok(builder.body(Full::new(bytes).map_err(|never| match never {}).boxed()).map_err(|e| e.to_string())?)
        }
    };

    let result = match timeout {
        Some(d) => match tokio::time::timeout(d, call).await {
            Ok(r) => r,
            Err(_) => Err(format!("上游超时（{}s）", d.as_secs())),
        },
        None => call.await,
    };

    let resp = match result {
        Ok(r) => r,
        Err(msg) => {
            log_request(&state, &format!("{} {} {} -> 502 ({}) [{:.2}s]", method, path, upstream.name, msg, started.elapsed().as_secs_f64()));
            return text_body(StatusCode::BAD_GATEWAY, msg);
        }
    };
    let status = resp.status();
    log_request(&state, &format!("{} {} {} -> {} ({}B) [{:.2}s]", method, path, upstream.name, status, body_len, started.elapsed().as_secs_f64()));
    resp
}

fn req_headers_for(upstream: &Upstream, body_len: usize) -> Vec<(HeaderName, HeaderValue)> {
    let mut out: Vec<(HeaderName, HeaderValue)> = Vec::new();
    for (k, v) in &upstream.headers {
        if HOP_BY_HOP.contains(&k.to_ascii_lowercase().as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (HeaderName::try_from(k.as_str()), HeaderValue::from_str(v)) {
            out.push((name, val));
        }
    }
    if body_len > 0 {
        if let Ok(v) = HeaderValue::from_str(&body_len.to_string()) {
            out.push((CONTENT_LENGTH, v));
        }
    }
    let key = decrypt_if_enc(&upstream.api_key).unwrap_or_default();
    if !key.is_empty() {
        let header = if upstream.auth_header.trim().is_empty() { "Authorization" } else { &upstream.auth_header };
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
        return Err("上游 base_url 必须以 http:// 或 https:// 开头".into());
    }
    // Clients commonly call http://127.0.0.1:6688/v1/chat/completions.
    // If the upstream base already ends with /v1, strip the leading /v1 to avoid /v1/v1/...
    let base_has_v1 = prefix.ends_with("/v1");
    let rest = if base_has_v1 {
        if path == "/v1" { "" } else { path.strip_prefix("/v1/").unwrap_or(path.trim_start_matches('/')) }
    } else {
        path.trim_start_matches('/')
    };
    let mut url = if rest.is_empty() { prefix } else { format!("{}/{}", prefix, rest) };
    if !query.is_empty() {
        url.push('?');
        url.push_str(query);
    }
    Uri::try_from(&url).map_err(|e| format!("无效上游 URL: {e}"))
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

fn rewrite_response_model(body: &[u8], map: &std::collections::HashMap<String, String>) -> Bytes {
    let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Bytes::copy_from_slice(body);
    };
    let rev: std::collections::HashMap<&str, &str> = map.iter().map(|(k, v)| (v.as_str(), k.as_str())).collect();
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
