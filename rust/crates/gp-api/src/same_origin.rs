//! Refuses state-changing requests (POST, PUT, PATCH, DELETE) that a browser says a page from somewhere else started
//! (port of `middleware/sameOrigin.js`). Requests with neither `Sec-Fetch-Site` nor `Origin` (scripts, bots, tests)
//! pass this check; they still need a session.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::json;

use crate::lan_only::json_no_store;

/// Axum middleware. `allowed` holds the extra origins (from `GHP_ALLOW_ORIGINS`) accepted when the check fails.
pub async fn same_origin(
    State(allowed): State<Arc<Vec<String>>>,
    req: Request,
    next: Next,
) -> Response {
    let ok = {
        let headers = req.headers();
        is_same_origin(
            req.method(),
            header_str(headers, "sec-fetch-site"),
            header_str(headers, "origin"),
            header_str(headers, header::HOST.as_str()),
            &allowed,
        )
    };
    if ok {
        return next.run(req).await;
    }
    json_no_store(
        StatusCode::FORBIDDEN,
        &json!({
            "error": "That request came from a different website or page than the panel, so it was refused. Use the panel's own page.",
            "code": "cross_origin",
        }),
    )
}

/// The header's value when present (an invalid UTF-8 value counts as an empty string, which fails the check).
fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|v| v.to_str().unwrap_or(""))
}

fn is_unsafe(method: &Method) -> bool {
    *method == Method::POST
        || *method == Method::PUT
        || *method == Method::PATCH
        || *method == Method::DELETE
}

/// Pure decision. `sec_fetch_site`, `origin` and `host` are the header values if the headers were sent.
/// `allowed` is the list of extra origins to accept when the check itself fails.
pub fn is_same_origin(
    method: &Method,
    sec_fetch_site: Option<&str>,
    origin: Option<&str>,
    host: Option<&str>,
    allowed: &[String],
) -> bool {
    if !is_unsafe(method) {
        return true;
    }
    let mut ok = true;
    if let Some(site) = sec_fetch_site {
        // "none" is the person typing or pasting the address; "same-origin" is the panel's own page.
        ok = site == "same-origin" || site == "none";
    } else if let Some(o) = origin {
        // An older browser: compare the page's address with this one's.
        ok = origin_matches_host(o, host);
    }
    if !ok {
        if let Some(o) = origin {
            if allowed.iter().any(|a| a == o) {
                ok = true;
            }
        }
    }
    ok
}

fn origin_matches_host(origin: &str, host: Option<&str>) -> bool {
    match (origin_host(origin), host) {
        (Some(from_origin), Some(host)) => from_origin == host,
        _ => false,
    }
}

/// The `host` of a URL parsed from an origin, as WHATWG `new URL(origin).host` reports it: lower-cased, with the
/// port only when it is not the scheme's default. Returns None where URL parsing would throw (for example `null`).
fn origin_host(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    let mut scheme_chars = scheme.bytes();
    let starts_alpha = scheme_chars.next().is_some_and(|b| b.is_ascii_alphabetic());
    if !starts_alpha
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // Drop any user:password@ part.
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host_part, port_part) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        authority.split_at(end + 1)
    } else {
        match authority.find(':') {
            Some(i) => authority.split_at(i),
            None => (authority, ""),
        }
    };
    if host_part.is_empty() {
        return None;
    }
    let host = host_part.to_ascii_lowercase();
    let port = if port_part.is_empty() {
        None
    } else {
        let digits = port_part.strip_prefix(':')?;
        if digits.is_empty() {
            None
        } else {
            let n: u16 = digits.parse().ok()?;
            if Some(n) == default_port(&scheme.to_ascii_lowercase()) {
                None
            } else {
                Some(n)
            }
        }
    };
    Some(match port {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::routing::post;
    use axum::Router;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const PANEL: &str = "192.168.1.20:8765";

    fn none() -> &'static [String] {
        &[]
    }

    #[test]
    fn safe_methods_are_never_checked() {
        for m in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(is_same_origin(
                &m,
                Some("cross-site"),
                Some("http://evil.com"),
                Some(PANEL),
                none()
            ));
        }
    }

    #[test]
    fn unsafe_methods_with_no_headers_pass() {
        for m in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(is_same_origin(&m, None, None, Some(PANEL), none()));
        }
    }

    #[test]
    fn sec_fetch_site_none_and_same_origin_pass() {
        assert!(is_same_origin(
            &Method::POST,
            Some("none"),
            None,
            None,
            none()
        ));
        assert!(is_same_origin(
            &Method::POST,
            Some("same-origin"),
            None,
            None,
            none()
        ));
        assert!(is_same_origin(
            &Method::DELETE,
            Some("same-origin"),
            Some("http://evil.com"),
            Some(PANEL),
            none()
        ));
    }

    #[test]
    fn sec_fetch_site_other_values_are_refused() {
        assert!(!is_same_origin(
            &Method::POST,
            Some("cross-site"),
            None,
            None,
            none()
        ));
        assert!(!is_same_origin(
            &Method::POST,
            Some("same-site"),
            None,
            None,
            none()
        ));
        assert!(!is_same_origin(&Method::POST, Some(""), None, None, none()));
        // Sec-Fetch-Site wins over Origin when both are present.
        let same = format!("http://{PANEL}");
        assert!(!is_same_origin(
            &Method::POST,
            Some("cross-site"),
            Some(same.as_str()),
            Some(PANEL),
            none()
        ));
    }

    #[test]
    fn origin_fallback_compares_host() {
        let same = format!("http://{PANEL}");
        assert!(is_same_origin(
            &Method::POST,
            None,
            Some(same.as_str()),
            Some(PANEL),
            none()
        ));
        assert!(!is_same_origin(
            &Method::POST,
            None,
            Some("http://evil.com"),
            Some(PANEL),
            none()
        ));
        // No Host header at all never matches.
        assert!(!is_same_origin(
            &Method::POST,
            None,
            Some(same.as_str()),
            None,
            none()
        ));
        // A different port is a different origin.
        assert!(!is_same_origin(
            &Method::POST,
            None,
            Some("http://192.168.1.20:9999"),
            Some(PANEL),
            none()
        ));
    }

    #[test]
    fn origin_host_normalises_like_the_url_parser() {
        assert_eq!(
            origin_host("http://Example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            origin_host("http://example.com:80").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            origin_host("http://example.com:443").as_deref(),
            Some("example.com:443")
        );
        assert_eq!(
            origin_host("https://example.com:443").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            origin_host("https://example.com:").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            origin_host("http://example.com:08080").as_deref(),
            Some("example.com:8080")
        );
        assert_eq!(
            origin_host("http://user:pw@example.com:81").as_deref(),
            Some("example.com:81")
        );
        assert_eq!(
            origin_host("http://[::1]:8080").as_deref(),
            Some("[::1]:8080")
        );
        assert_eq!(origin_host("http://[::1]").as_deref(), Some("[::1]"));
        assert_eq!(
            origin_host("chrome-extension://abc").as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn origin_host_rejects_what_url_parsing_rejects() {
        assert_eq!(origin_host("null"), None);
        assert_eq!(origin_host(""), None);
        assert_eq!(origin_host("://example.com"), None);
        assert_eq!(origin_host("1http://example.com"), None);
        assert_eq!(origin_host("http://"), None);
        assert_eq!(origin_host("http://:80"), None);
        assert_eq!(origin_host("http://example.com:abc"), None);
        assert_eq!(origin_host("http://example.com:99999"), None);
        assert_eq!(origin_host("http://[::1"), None);
    }

    #[test]
    fn origin_path_and_query_are_ignored() {
        assert_eq!(
            origin_host("http://example.com/path?x=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            origin_host("http://example.com#frag").as_deref(),
            Some("example.com")
        );
    }

    #[test]
    fn allowed_origin_list_rescues_a_failed_check() {
        let allowed = vec!["http://localhost:5173".to_string()];
        assert!(is_same_origin(
            &Method::POST,
            Some("cross-site"),
            Some("http://localhost:5173"),
            Some(PANEL),
            &allowed
        ));
        assert!(is_same_origin(
            &Method::POST,
            None,
            Some("http://localhost:5173"),
            Some(PANEL),
            &allowed
        ));
        assert!(!is_same_origin(
            &Method::POST,
            Some("cross-site"),
            Some("http://localhost:9999"),
            Some(PANEL),
            &allowed
        ));
        // The list cannot rescue a request with no Origin.
        assert!(!is_same_origin(
            &Method::POST,
            Some("cross-site"),
            None,
            Some(PANEL),
            &allowed
        ));
    }

    fn app(allowed: Vec<String>) -> Router {
        Router::new()
            .route("/x", post(|| async { "ok" }).get(|| async { "get" }))
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(allowed),
                same_origin,
            ))
    }

    async fn send(app: Router, req: axum::http::Request<Body>) -> (StatusCode, String) {
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn cross_site_post_is_refused_with_json() {
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/x")
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(app(vec![]), req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body,
            r#"{"error":"That request came from a different website or page than the panel, so it was refused. Use the panel's own page.","code":"cross_origin"}"#
        );
    }

    #[tokio::test]
    async fn same_origin_post_reaches_the_handler() {
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/x")
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(app(vec![]), req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn get_is_never_refused() {
        let req = HttpRequest::builder()
            .uri("/x")
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(app(vec![]), req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "get");
    }

    #[tokio::test]
    async fn origin_fallback_and_allowed_list_work_through_the_router() {
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/x")
            .header("origin", "http://localhost:5173")
            .header("host", PANEL)
            .body(Body::empty())
            .unwrap();
        let (status, _) = send(app(vec!["http://localhost:5173".into()]), req).await;
        assert_eq!(status, StatusCode::OK);

        let req = HttpRequest::builder()
            .method("DELETE")
            .uri("/x")
            .header("origin", "http://evil.com")
            .header("host", PANEL)
            .body(Body::empty())
            .unwrap();
        let (status, _) = send(app(vec![]), req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
