use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, Response, StatusCode};
use axum::Router;
use bytes::Bytes;
use http_body_util::BodyExt;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::guard::WordGuard;
use crate::jsonrewrite;
use crate::log;

const MAX_BODY: usize = 64 * 1024 * 1024;
const READ_IDLE: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub struct Proxy {
    upstream: String,
    guard: Arc<WordGuard>,
    http: reqwest::Client,
}

impl Proxy {
    pub fn new(upstream: String, guard: Arc<WordGuard>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(30))
            // Overall timeout is a backstop; stream idle disconnect uses READ_IDLE per read.
            .timeout(Duration::from_secs(24 * 60 * 60))
            .build()
            .map_err(|err| format!("failed to create HTTP client: {err}"))?;
        Ok(Self {
            upstream,
            guard,
            http,
        })
    }
}

pub fn router(proxy: Proxy) -> Router {
    Router::new().fallback(handle).with_state(proxy)
}

async fn handle(State(proxy): State<Proxy>, req: Request) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let method = parts.method.clone();
    let path = parts.uri.path().to_string();
    let query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let masked_endpoint = is_masked_endpoint(&method, &path);

    let body = match read_limited(body).await {
        Ok(body) => body,
        Err(err) => {
            log::warn(&format!("{method} {path} {err}"));
            return text_response(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
        }
    };

    let mut headers = parts.headers;
    let mut outgoing = body.clone();
    if masked_endpoint && !body.is_empty() {
        match mask_request(&proxy.guard, &body) {
            Ok(masked) => {
                let hit = proxy.guard.contains_placeholder(&masked);
                log::info(&format!(
                    "→ {method} {path}  masked={}  bytes={}",
                    if hit { "True" } else { "False" },
                    masked.len()
                ));
                headers.insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("application/json; charset=utf-8"),
                );
                outgoing = Bytes::from(masked);
            }
            Err(()) => log::warn("request body is not JSON; forwarding as-is"),
        }
    } else {
        log::info(&format!("→ {method} {path} (passthrough)"));
    }

    let url = format!("{}{query}", proxy.upstream);
    let upstream_headers = forward_request_headers(&headers);
    let pending = proxy
        .http
        .request(method, &url)
        .headers(upstream_headers)
        .body(outgoing)
        .send();
    let resp = match tokio::time::timeout(READ_IDLE, pending).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => {
            log::error(&format!("upstream request failed {path}: {err}"));
            return text_response(StatusCode::BAD_GATEWAY, "bad gateway");
        }
        Err(_) => {
            log::error(&format!("upstream request timed out {path}"));
            return text_response(StatusCode::GATEWAY_TIMEOUT, "gateway timeout");
        }
    };

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if masked_endpoint && content_type.contains("text/event-stream") {
        return stream_sse(proxy.guard.clone(), status, &resp_headers, resp);
    }
    if masked_endpoint && content_type.contains("json") {
        return finish_json(proxy.guard.as_ref(), status, &resp_headers, resp).await;
    }
    stream_raw(status, &resp_headers, resp)
}

fn is_masked_endpoint(method: &Method, path: &str) -> bool {
    method == Method::POST
        && (path.ends_with("/v1/messages") || path.ends_with("/v1/messages/count_tokens"))
}

fn mask_request(guard: &WordGuard, body: &Bytes) -> Result<String, ()> {
    let text = std::str::from_utf8(body).map_err(|_| ())?;
    jsonrewrite::map_strings(text, |value| guard.mask(value))
}

async fn read_limited(body: Body) -> Result<Bytes, &'static str> {
    let mut data = Vec::new();
    let mut body = std::pin::pin!(body);
    while let Some(frame) = body.as_mut().frame().await {
        let frame = frame.map_err(|_| "failed to read request body")?;
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        if data.len().saturating_add(bytes.len()) > MAX_BODY {
            return Err("request body exceeds 64MB");
        }
        data.extend_from_slice(&bytes);
    }
    Ok(Bytes::from(data))
}

fn forward_request_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers.iter() {
        if is_request_hop(name.as_str()) {
            continue;
        }
        out.append(name, value.clone());
    }
    out.insert(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("identity"),
    );
    out
}

fn is_request_hop(name: &str) -> bool {
    name == "accept-encoding" || is_response_hop(name)
}

fn is_response_hop(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "upgrade"
            | "content-encoding"
    )
}

fn copy_response_headers(
    builder: axum::http::response::Builder,
    headers: &HeaderMap,
) -> axum::http::response::Builder {
    let mut builder = builder;
    for (name, value) in headers.iter() {
        if is_response_hop(name.as_str()) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder
}

async fn finish_json(
    guard: &WordGuard,
    status: StatusCode,
    headers: &HeaderMap,
    mut resp: reqwest::Response,
) -> Response<Body> {
    let data = match read_upstream(&mut resp).await {
        Ok(data) => data,
        Err(err) => {
            log::error(&format!("failed to read upstream response: {err}"));
            return text_response(StatusCode::BAD_GATEWAY, "bad gateway");
        }
    };
    let body = match std::str::from_utf8(&data) {
        Ok(text) => match jsonrewrite::map_strings(text, |value| guard.unmask(value)) {
            Ok(rewritten) => Bytes::from(rewritten),
            Err(()) => {
                log::warn("response JSON could not be restored; returning as-is");
                data
            }
        },
        Err(_) => data,
    };
    copy_response_headers(Response::builder().status(status), headers)
        .body(Body::from(body))
        .unwrap_or_else(|_| text_response(StatusCode::BAD_GATEWAY, "bad gateway"))
}

fn stream_sse(
    guard: Arc<WordGuard>,
    status: StatusCode,
    headers: &HeaderMap,
    mut resp: reqwest::Response,
) -> Response<Body> {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        let mut buf = Vec::new();
        loop {
            if buf.len() > MAX_BODY {
                log::error("SSE line exceeds 64MB");
                let _ = tx
                    .send(Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "sse line too large",
                    )))
                    .await;
                return;
            }
            match tokio::time::timeout(READ_IDLE, resp.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    buf.extend_from_slice(&chunk);
                    if !flush_sse_lines(&guard, &mut buf, &tx).await {
                        return;
                    }
                }
                Ok(Ok(None)) => {
                    if !buf.is_empty() {
                        let _ = tx
                            .send(Ok(Bytes::from(process_sse_line(&guard, &buf))))
                            .await;
                    }
                    return;
                }
                Ok(Err(err)) => {
                    log::error(&format!("failed to read upstream stream: {err}"));
                    let _ = tx.send(Err(std::io::Error::other(err.to_string()))).await;
                    return;
                }
                Err(_) => {
                    log::error("upstream stream idle timeout");
                    let _ = tx
                        .send(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "idle timeout",
                        )))
                        .await;
                    return;
                }
            }
        }
    });
    copy_response_headers(Response::builder().status(status), headers)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| text_response(StatusCode::BAD_GATEWAY, "bad gateway"))
}

async fn flush_sse_lines(
    guard: &WordGuard,
    buf: &mut Vec<u8>,
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
) -> bool {
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        let line = &line[..line.len() - 1];
        let mut processed = process_sse_line(guard, line);
        processed.push(b'\n');
        if tx.send(Ok(Bytes::from(processed))).await.is_err() {
            return false;
        }
    }
    true
}

fn stream_raw(
    status: StatusCode,
    headers: &HeaderMap,
    mut resp: reqwest::Response,
) -> Response<Body> {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        loop {
            match tokio::time::timeout(READ_IDLE, resp.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    if tx.send(Ok(chunk)).await.is_err() {
                        return;
                    }
                }
                Ok(Ok(None)) => return,
                Ok(Err(err)) => {
                    log::error(&format!("failed to read upstream response: {err}"));
                    let _ = tx.send(Err(std::io::Error::other(err.to_string()))).await;
                    return;
                }
                Err(_) => {
                    log::error("upstream response idle timeout");
                    let _ = tx
                        .send(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "idle timeout",
                        )))
                        .await;
                    return;
                }
            }
        }
    });
    copy_response_headers(Response::builder().status(status), headers)
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| text_response(StatusCode::BAD_GATEWAY, "bad gateway"))
}

async fn read_upstream(resp: &mut reqwest::Response) -> Result<Bytes, String> {
    let mut data = Vec::new();
    loop {
        match tokio::time::timeout(READ_IDLE, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if data.len().saturating_add(chunk.len()) > MAX_BODY {
                    return Err("response body exceeds 64MB".into());
                }
                data.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => return Ok(Bytes::from(data)),
            Ok(Err(err)) => return Err(err.to_string()),
            Err(_) => return Err("upstream read timed out".into()),
        }
    }
}

fn process_sse_line(guard: &WordGuard, line: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(line);
    if let Some(rest) = text.strip_prefix("data:") {
        let data = rest.trim();
        if !data.is_empty() && data != "[DONE]" {
            if let Ok(rewritten) = jsonrewrite::map_strings(data, |value| guard.unmask(value)) {
                return format!("data: {rewritten}").into_bytes();
            }
        }
    }
    line.to_vec()
}

fn text_response(status: StatusCode, body: &'static str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(body))
        .expect("text response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Request;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    struct Upstream {
        url: String,
        seen: Arc<Mutex<Seen>>,
    }

    struct Seen {
        body: Vec<u8>,
        auth: String,
        path: String,
    }

    async fn spawn_upstream() -> Upstream {
        let seen = Arc::new(Mutex::new(Seen {
            body: Vec::new(),
            auth: String::new(),
            path: String::new(),
        }));
        let recorded = seen.clone();
        let app = Router::new().fallback(move |req: Request| {
            let recorded = recorded.clone();
            async move {
                let (parts, body) = req.into_parts();
                let bytes = body.collect().await.unwrap().to_bytes();
                {
                    let mut slot = recorded.lock().unwrap();
                    slot.body = bytes.to_vec();
                    slot.auth = parts
                        .headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    slot.path = parts.uri.path().to_string();
                }
                let accept = parts
                    .headers
                    .get(header::ACCEPT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if accept.contains("text/event-stream") {
                    let payload = json_string(&String::from_utf8_lossy(&bytes));
                    let line = format!("data: {{\"delta\":{payload}}}\n\n");
                    return Response::builder()
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .header("x-request-id", "req-sse")
                        .body(Body::from(line))
                        .unwrap();
                }
                if parts.uri.path() == "/v1/models" {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"models":["cat"]}"#))
                        .unwrap();
                }
                let payload = json_string(&String::from_utf8_lossy(&bytes));
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-request-id", "req-json")
                    .body(Body::from(format!(r#"{{"echo":{payload}}}"#)))
                    .unwrap()
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Upstream {
            url: format!("http://127.0.0.1:{port}"),
            seen,
        }
    }

    async fn spawn_proxy(upstream: &str) -> String {
        let guard = Arc::new(WordGuard::new(vec!["cat".into()], true, true));
        let proxy = Proxy::new(upstream.to_string(), guard).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, router(proxy)).await.unwrap();
        });
        format!("http://127.0.0.1:{port}")
    }

    fn json_string(value: &str) -> String {
        let mut encoded = String::from("\"");
        for ch in value.chars() {
            match ch {
                '"' => encoded.push_str("\\\""),
                '\\' => encoded.push_str("\\\\"),
                '\n' => encoded.push_str("\\n"),
                c => encoded.push(c),
            }
        }
        encoded.push('"');
        encoded
    }

    #[tokio::test]
    async fn masks_request_and_unmasks_json_response() {
        let upstream = spawn_upstream().await;
        let proxy = spawn_proxy(&upstream.url).await;
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{proxy}/v1/messages"))
            .header(header::AUTHORIZATION, "Bearer secret")
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"content":"a cat."}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(
            resp.headers()
                .get("x-request-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "req-json"
        );
        let text = resp.text().await.unwrap();
        assert!(text.contains("a cat."), "{text}");
        assert!(!text.contains("⟦SG0⟧"), "{text}");

        let seen = upstream.seen.lock().unwrap();
        let forwarded = String::from_utf8(seen.body.clone()).unwrap();
        assert_eq!(seen.auth, "Bearer secret");
        assert!(forwarded.contains("⟦SG0⟧"), "{forwarded}");
        assert!(!forwarded.contains("cat"), "{forwarded}");
    }

    #[tokio::test]
    async fn unmasks_sse_and_leaves_other_routes_alone() {
        let upstream = spawn_upstream().await;
        let proxy = spawn_proxy(&upstream.url).await;
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{proxy}/v1/messages"))
            .header(header::ACCEPT, "text/event-stream")
            .body(r#"{"content":"cat"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let text = resp.text().await.unwrap();
        assert!(text.contains("cat"), "{text}");
        assert!(!text.contains("⟦SG0⟧"), "{text}");
        assert!(text.starts_with("data: "), "{text}");

        let resp = client
            .get(format!("{proxy}/v1/models"))
            .send()
            .await
            .unwrap();
        let models = resp.text().await.unwrap();
        assert!(models.contains("cat"), "{models}");
        let seen = upstream.seen.lock().unwrap();
        assert_eq!(seen.path, "/v1/models");
        assert!(seen.body.is_empty());
    }

    #[test]
    fn endpoint_selection() {
        assert!(is_masked_endpoint(&Method::POST, "/v1/messages"));
        assert!(is_masked_endpoint(
            &Method::POST,
            "/anthropic/v1/messages/count_tokens"
        ));
        assert!(!is_masked_endpoint(&Method::POST, "/v1/models"));
        assert!(!is_masked_endpoint(&Method::GET, "/v1/messages"));
    }
}
