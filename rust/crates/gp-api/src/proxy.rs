//! Reverse proxy to the Node app.
//!
//! [`proxy`] forwards every request to the Node backend on the loopback address
//! given to [`ProxyState::new`]. Request and response bodies are streamed, the
//! `Host` header is preserved, websocket-style upgrades are tunnelled and
//! hop-by-hop headers are stripped on each side.

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, Version};
use axum::response::{IntoResponse, Response};
use hyper::upgrade::OnUpgrade;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const X_FORWARDED_FOR: &str = "x-forwarded-for";
const X_FORWARDED_PROTO: &str = "x-forwarded-proto";
const UNREACHABLE_BODY: &str = r#"{"error":"The panel backend is not reachable."}"#;

/// Shared state for [`proxy`]: the upstream address and a pooled HTTP/1 client.
#[derive(Clone)]
pub struct ProxyState {
    upstream: SocketAddr,
    client: Client<HttpConnector, Body>,
}

impl ProxyState {
    /// Creates a proxy state that forwards requests to `upstream`.
    pub fn new(upstream: SocketAddr) -> ProxyState {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(connector);
        ProxyState { upstream, client }
    }
}

/// Forwards the request to the Node app and streams the response back.
///
/// Usable as an axum fallback handler. Requires the router to be served with
/// `into_make_service_with_connect_info::<SocketAddr>()`.
pub async fn proxy(
    State(state): State<ProxyState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
) -> Response {
    let is_upgrade = req.headers().contains_key(header::UPGRADE);
    let client_upgrade = if is_upgrade {
        Some(hyper::upgrade::on(&mut req))
    } else {
        None
    };

    let path_and_query = req
        .uri()
        .path_and_query()
        .map_or("/", |pq| pq.as_str())
        .to_owned();
    let uri = match format!("http://{}{}", state.upstream, path_and_query).parse::<Uri>() {
        Ok(uri) => uri,
        Err(err) => {
            tracing::warn!(error = %err, "proxy: could not build upstream URI");
            return bad_gateway();
        }
    };

    let (mut parts, body) = req.into_parts();
    parts.uri = uri;
    parts.version = Version::HTTP_11;
    strip_hop_by_hop(&mut parts.headers, is_upgrade);
    if is_upgrade {
        parts
            .headers
            .insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    }
    add_forwarded_headers(&mut parts.headers, peer);

    let mut upstream_resp = match state.client.request(Request::from_parts(parts, body)).await {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(upstream = %state.upstream, error = ?err, "proxy: panel backend not reachable");
            return bad_gateway();
        }
    };

    let upgrade = match (
        upstream_resp.status() == StatusCode::SWITCHING_PROTOCOLS,
        client_upgrade,
    ) {
        (true, Some(client_up)) => Some((client_up, hyper::upgrade::on(&mut upstream_resp))),
        (true, None) => {
            tracing::warn!(
                upstream = %state.upstream,
                "proxy: upstream switched protocols without a client upgrade request"
            );
            return bad_gateway();
        }
        (false, _) => None,
    };
    let upgrading = upgrade.is_some();

    let (mut parts, body) = upstream_resp.into_parts();
    strip_hop_by_hop(&mut parts.headers, upgrading);
    if upgrading {
        parts
            .headers
            .insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    }

    match upgrade {
        Some((client_up, upstream_up)) => {
            tokio::spawn(tunnel(client_up, upstream_up));
            Response::from_parts(parts, Body::empty())
        }
        None => Response::from_parts(parts, Body::new(body)),
    }
}

/// Copies bytes both ways between the two upgraded connections.
async fn tunnel(client: OnUpgrade, upstream: OnUpgrade) {
    let (client, upstream) = match tokio::try_join!(client, upstream) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::debug!(error = %err, "proxy: upgrade handshake failed");
            return;
        }
    };
    let mut client = TokioIo::new(client);
    let mut upstream = TokioIo::new(upstream);
    match tokio::io::copy_bidirectional(&mut client, &mut upstream).await {
        Ok((to_upstream, to_client)) => {
            tracing::debug!(to_upstream, to_client, "proxy: upgraded connection closed");
        }
        Err(err) => tracing::debug!(error = %err, "proxy: upgraded connection error"),
    }
}

fn bad_gateway() -> Response {
    (
        StatusCode::BAD_GATEWAY,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        UNREACHABLE_BODY,
    )
        .into_response()
}

/// Removes hop-by-hop headers, including any named in `Connection`.
/// With `keep_upgrade` the `Upgrade` header and the `upgrade` token are kept.
fn strip_hop_by_hop(headers: &mut HeaderMap, keep_upgrade: bool) {
    let listed: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    for token in &listed {
        if keep_upgrade && token == "upgrade" {
            continue;
        }
        if let Ok(name) = HeaderName::from_bytes(token.as_bytes()) {
            headers.remove(name);
        }
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
    ] {
        headers.remove(name);
    }
    if !keep_upgrade {
        headers.remove(header::UPGRADE);
    }
}

/// Appends the peer IP to `X-Forwarded-For` and sets `X-Forwarded-Proto` if absent.
fn add_forwarded_headers(headers: &mut HeaderMap, peer: SocketAddr) {
    let mut hops: Vec<String> = headers
        .get_all(X_FORWARDED_FOR)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_owned)
        .collect();
    hops.push(peer.ip().to_string());
    if let Ok(value) = HeaderValue::from_str(&hops.join(", ")) {
        headers.insert(X_FORWARDED_FOR, value);
    }
    if !headers.contains_key(X_FORWARDED_PROTO) {
        headers.insert(X_FORWARDED_PROTO, HeaderValue::from_static("http"));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use axum::body::to_bytes;
    use axum::Router;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn bind() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, addr)
    }

    async fn serve_proxy(upstream: SocketAddr) -> SocketAddr {
        let (listener, addr) = bind().await;
        let app = Router::new()
            .fallback(proxy)
            .with_state(ProxyState::new(upstream));
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        addr
    }

    async fn serve_upstream(app: Router) -> SocketAddr {
        let (listener, addr) = bind().await;
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        addr
    }

    /// Writes head and body on a fresh connection and reads until the server closes it.
    async fn send(addr: SocketAddr, head: &str, body: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        raw
    }

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    fn split(raw: &[u8]) -> (String, &[u8]) {
        let end = find(raw, b"\r\n\r\n").expect("response has a head");
        (
            String::from_utf8_lossy(&raw[..end]).into_owned(),
            &raw[end + 4..],
        )
    }

    fn has_header(head: &str, name: &str) -> bool {
        head.lines().skip(1).any(|line| {
            line.split(':')
                .next()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(name))
        })
    }

    async fn read_head(stream: &mut TcpStream) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while find(&buf, b"\r\n\r\n").is_none() {
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "connection closed before end of head");
            buf.extend_from_slice(&chunk[..n]);
        }
        buf
    }

    #[tokio::test]
    async fn get_passes_path_query_status_and_body_with_forwarding_headers() {
        let upstream = serve_upstream(Router::new().fallback(|req: Request| async move {
            let get = |name: HeaderName| {
                req.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-")
                    .to_owned()
            };
            let host = get(header::HOST);
            let xff = get(HeaderName::from_static("x-forwarded-for"));
            let xfp = get(HeaderName::from_static("x-forwarded-proto"));
            let pq = req
                .uri()
                .path_and_query()
                .map_or("", |p| p.as_str())
                .to_owned();
            (StatusCode::CREATED, format!("{pq}\n{host}\n{xff}\n{xfp}"))
        }))
        .await;
        let proxy_addr = serve_proxy(upstream).await;

        let raw = send(
            proxy_addr,
            "GET /api/state?verbose=1 HTTP/1.1\r\nHost: panel.test:7000\r\nX-Forwarded-For: 10.0.0.9\r\nConnection: close\r\n\r\n",
            b"",
        )
        .await;
        let (head, body) = split(&raw);
        assert!(head.starts_with("HTTP/1.1 201"), "{head}");
        assert_eq!(
            body,
            &b"/api/state?verbose=1\npanel.test:7000\n10.0.0.9, 127.0.0.1\nhttp"[..]
        );
    }

    #[tokio::test]
    async fn large_post_body_arrives_intact() {
        let upstream = serve_upstream(Router::new().fallback(|req: Request| async move {
            let bytes = to_bytes(req.into_body(), usize::MAX).await.unwrap();
            (StatusCode::OK, bytes)
        }))
        .await;
        let proxy_addr = serve_proxy(upstream).await;

        let payload: Vec<u8> = (0..5 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        let head = format!(
            "POST /upload HTTP/1.1\r\nHost: panel.test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        let raw = send(proxy_addr, &head, &payload).await;
        let (h, body) = split(&raw);
        assert!(h.starts_with("HTTP/1.1 200"), "{h}");
        assert_eq!(body.len(), payload.len());
        assert!(body == payload.as_slice(), "uploaded bytes differ");
    }

    #[tokio::test]
    async fn sse_event_reaches_client_before_second_event_is_sent() {
        let (listener, upstream) = bind().await;
        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            read_head(&mut s).await;
            s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n9\r\ndata: 1\n\n\r\n",
            )
            .await
            .unwrap();
            go_rx.await.ok();
            s.write_all(b"9\r\ndata: 2\n\n\r\n0\r\n\r\n").await.unwrap();
            s.shutdown().await.ok();
        });
        let proxy_addr = serve_proxy(upstream).await;

        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        client
            .write_all(
                b"GET /events HTTP/1.1\r\nHost: panel.test\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0u8; 1024];
        while find(&seen, b"data: 1\n\n").is_none() {
            let n = tokio::time::timeout(Duration::from_secs(5), client.read(&mut chunk))
                .await
                .expect("first event was not streamed in time")
                .unwrap();
            assert!(n > 0, "closed before first event");
            seen.extend_from_slice(&chunk[..n]);
        }
        assert!(find(&seen, b"data: 2").is_none());

        go_tx.send(()).ok();
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest))
            .await
            .expect("stream did not finish")
            .unwrap();
        seen.extend_from_slice(&rest);
        assert!(find(&seen, b"data: 2\n\n").is_some());
    }

    #[tokio::test]
    async fn upgrade_is_tunnelled_bidirectionally() {
        let upstream = serve_upstream(Router::new().fallback(|mut req: Request| async move {
            let on_upgrade = hyper::upgrade::on(&mut req);
            tokio::spawn(async move {
                if let Ok(upgraded) = on_upgrade.await {
                    let (mut r, mut w) = tokio::io::split(TokioIo::new(upgraded));
                    tokio::io::copy(&mut r, &mut w).await.ok();
                }
            });
            (
                StatusCode::SWITCHING_PROTOCOLS,
                [(header::CONNECTION, "upgrade"), (header::UPGRADE, "echo")],
            )
        }))
        .await;
        let proxy_addr = serve_proxy(upstream).await;

        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        client
            .write_all(b"GET /ws HTTP/1.1\r\nHost: panel.test\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n")
            .await
            .unwrap();
        let head_raw = tokio::time::timeout(Duration::from_secs(5), read_head(&mut client))
            .await
            .expect("no 101 response");
        let head = String::from_utf8_lossy(&head_raw).to_ascii_lowercase();
        assert!(head.starts_with("http/1.1 101"), "{head}");
        assert!(head.contains("upgrade: echo"), "{head}");

        client.write_all(b"hello upgraded").await.unwrap();
        let mut echo = [0u8; 14];
        tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut echo))
            .await
            .expect("echo timed out")
            .unwrap();
        assert_eq!(&echo, b"hello upgraded");
    }

    #[tokio::test]
    async fn unreachable_upstream_returns_json_502() {
        let (listener, dead) = bind().await;
        drop(listener);
        let proxy_addr = serve_proxy(dead).await;

        let raw = send(
            proxy_addr,
            "GET / HTTP/1.1\r\nHost: panel.test\r\nConnection: close\r\n\r\n",
            b"",
        )
        .await;
        let (head, body) = split(&raw);
        let lower = head.to_ascii_lowercase();
        assert!(lower.starts_with("http/1.1 502"), "{head}");
        assert!(lower.contains("content-type: application/json"), "{head}");
        assert!(lower.contains("cache-control: no-store"), "{head}");
        assert_eq!(body, UNREACHABLE_BODY.as_bytes());
    }

    #[tokio::test]
    async fn redirect_passes_through_unchanged() {
        let upstream = serve_upstream(
            Router::new()
                .fallback(|| async { (StatusCode::FOUND, [(header::LOCATION, "/elsewhere")]) }),
        )
        .await;
        let proxy_addr = serve_proxy(upstream).await;

        let raw = send(
            proxy_addr,
            "GET /old HTTP/1.1\r\nHost: panel.test\r\nConnection: close\r\n\r\n",
            b"",
        )
        .await;
        let (head, _) = split(&raw);
        assert!(head.starts_with("HTTP/1.1 302"), "{head}");
        assert!(
            head.to_ascii_lowercase().contains("location: /elsewhere"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn hop_by_hop_headers_from_upstream_are_not_forwarded() {
        let upstream = serve_upstream(Router::new().fallback(|| async {
            (
                StatusCode::OK,
                [
                    (HeaderName::from_static("keep-alive"), "timeout=5"),
                    (HeaderName::from_static("te"), "trailers"),
                    (header::CONTENT_TYPE, "text/plain"),
                ],
                "ok",
            )
        }))
        .await;
        let proxy_addr = serve_proxy(upstream).await;

        let raw = send(
            proxy_addr,
            "GET / HTTP/1.1\r\nHost: panel.test\r\nConnection: close\r\n\r\n",
            b"",
        )
        .await;
        let (head, body) = split(&raw);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(!has_header(&head, "keep-alive"), "{head}");
        assert!(!has_header(&head, "te"), "{head}");
        assert!(has_header(&head, "content-type"), "{head}");
        assert_eq!(body, b"ok");
    }
}
