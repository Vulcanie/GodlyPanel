//! Static UI serving with SPA fallback.
//!
//! Mirrors the UI block of the Node app (`src/server/app.js`): files in the build
//! are served as they are, any other GET falls back to `index.html`, `/api/*`
//! answers 404 JSON, and a missing build answers 503.

use std::path::PathBuf;

use axum::body::Body;
use axum::extract::Request;
use axum::http::request::Parts;
use axum::http::{header, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use tower::Service;
use tower_http::services::{ServeDir, ServeFile};

/// Hashed build output under an `assets` directory never changes, so it may be kept for a year.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
/// Everything else (index.html and the SPA fallback included) is revalidated on each request.
const REVALIDATE: &str = "no-cache";
const TEXT_PLAIN: &str = "text/plain; charset=utf-8";
const NOT_BUILT: &str = "UI has not been built yet. Run: npm run build:ui";

/// The UI router, for use as the fallback service of the main router: any request no API route answered lands here.
///
/// `ui_dir` is the built UI. When it is `None`, or has no `index.html`, every GET answers 503.
pub fn static_ui(ui_dir: Option<PathBuf>) -> Router {
    let ui_dir = ui_dir.filter(|dir| dir.join("index.html").is_file());
    Router::new().fallback(move |req: Request| serve(ui_dir.clone(), req))
}

async fn serve(ui_dir: Option<PathBuf>, req: Request) -> Response {
    let (parts, _body) = req.into_parts();
    let path = parts.uri.path().to_owned();

    if path.starts_with("/api/") {
        let mut res = respond(
            StatusCode::NOT_FOUND,
            "application/json; charset=utf-8",
            serde_json::json!({ "error": "API route not found" }).to_string(),
        );
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return res;
    }

    // Like Express, only GET and HEAD reach the UI; anything else is an unmatched route.
    if parts.method != Method::GET && parts.method != Method::HEAD {
        return cannot(&parts.method, &parts.uri);
    }

    let ui_dir = match ui_dir {
        Some(dir) => dir,
        None => {
            return respond(
                StatusCode::SERVICE_UNAVAILABLE,
                TEXT_PLAIN,
                NOT_BUILT.to_owned(),
            )
        }
    };

    let segments = match decoded_segments(&path) {
        Some(segments) => segments,
        None => return respond(StatusCode::NOT_FOUND, TEXT_PLAIN, "Not found".to_owned()),
    };
    let asset = segments.len() > 1 && segments[..segments.len() - 1].iter().any(|s| s == "assets");

    let mut files = ServeDir::new(&ui_dir).append_index_html_on_directories(true);
    let served = match files.call(copy_request(&parts)).await {
        Ok(res) => res,
        Err(never) => match never {},
    };
    if served.status() != StatusCode::NOT_FOUND {
        let cache = if asset { IMMUTABLE } else { REVALIDATE };
        return with_cache(served.map(Body::new), cache);
    }

    // SPA fallback: anything that is not a file gets the app shell.
    let mut index = ServeFile::new(ui_dir.join("index.html"));
    match index.call(copy_request(&parts)).await {
        Ok(res) => with_cache(res.map(Body::new), REVALIDATE),
        Err(never) => match never {},
    }
}

/// Percent-decode `path` and split it into segments. `None` for anything that could leave the
/// build directory (`..`, backslashes, NUL) or that is not valid UTF-8 once decoded.
fn decoded_segments(path: &str) -> Option<Vec<String>> {
    let decoded = percent_decode(path)?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    let mut segments = Vec::new();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => segments.push(other.to_owned()),
        }
    }
    Some(segments)
}

fn percent_decode(raw: &str) -> Option<String> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = hex(*bytes.get(i + 1)?)?;
            let low = hex(*bytes.get(i + 2)?)?;
            out.push(high * 16 + low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A fresh request carrying the method, URI and headers of `parts` (no body), for the file services.
fn copy_request(parts: &Parts) -> Request {
    let mut req = Request::new(Body::empty());
    *req.method_mut() = parts.method.clone();
    *req.uri_mut() = parts.uri.clone();
    *req.headers_mut() = parts.headers.clone();
    req
}

fn respond(status: StatusCode, content_type: &'static str, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

fn with_cache(mut res: Response, cache: &'static str) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    res
}

/// Express's answer for a method no route handles: a 404 HTML page naming the request.
fn cannot(method: &Method, uri: &Uri) -> Response {
    let target = uri
        .path_and_query()
        .map_or_else(|| uri.path().to_owned(), |pq| pq.as_str().to_owned());
    let body = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>Cannot {} {}</pre>\n</body>\n</html>\n",
        method,
        escape_html(&target)
    );
    let mut res = respond(StatusCode::NOT_FOUND, "text/html; charset=utf-8", body);
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'"),
    );
    res.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use axum::http::HeaderMap;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// A temp dir holding `ui/` (index.html, one asset, one root file) and a secret beside it.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        std::fs::create_dir_all(ui.join("assets")).unwrap();
        std::fs::write(ui.join("index.html"), "<!doctype html><title>panel</title>").unwrap();
        std::fs::write(ui.join("assets").join("app-1a2b.js"), "console.log('app')").unwrap();
        std::fs::write(ui.join("robots.txt"), "User-agent: *").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "TOP SECRET").unwrap();
        (dir, ui)
    }

    async fn send(app: &Router, method: Method, uri: &str) -> (StatusCode, HeaderMap, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let (parts, body) = res.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    fn header_of(headers: &HeaderMap, name: header::HeaderName) -> &str {
        headers.get(name).unwrap().to_str().unwrap()
    }

    #[tokio::test]
    async fn index_at_root_is_revalidated() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, body) = send(&app, Method::GET, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(header_of(&headers, header::CONTENT_TYPE).starts_with("text/html"));
        assert_eq!(header_of(&headers, header::CACHE_CONTROL), "no-cache");
        assert!(body.contains("<title>panel</title>"));
    }

    #[tokio::test]
    async fn asset_gets_type_and_immutable_cache() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, body) = send(&app, Method::GET, "/assets/app-1a2b.js").await;
        assert_eq!(status, StatusCode::OK);
        assert!(header_of(&headers, header::CONTENT_TYPE).contains("javascript"));
        assert_eq!(
            header_of(&headers, header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(body, "console.log('app')");
    }

    #[tokio::test]
    async fn root_file_is_revalidated_with_its_type() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, _) = send(&app, Method::GET, "/robots.txt").await;
        assert_eq!(status, StatusCode::OK);
        assert!(header_of(&headers, header::CONTENT_TYPE).starts_with("text/plain"));
        assert_eq!(header_of(&headers, header::CACHE_CONTROL), "no-cache");
    }

    #[tokio::test]
    async fn spa_fallback_serves_index() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, body) = send(&app, Method::GET, "/servers/12").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("<title>panel</title>"));
        assert_eq!(header_of(&headers, header::CACHE_CONTROL), "no-cache");
    }

    #[tokio::test]
    async fn unknown_api_path_is_404_json() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, body) = send(&app, Method::GET, "/api/nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(header_of(&headers, header::CONTENT_TYPE).starts_with("application/json"));
        assert_eq!(header_of(&headers, header::CACHE_CONTROL), "no-store");
        assert_eq!(body, r#"{"error":"API route not found"}"#);

        let (status, _, _) = send(&app, Method::POST, "/api/nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn no_build_is_503_text() {
        let dir = tempfile::tempdir().unwrap();
        for ui in [None, Some(dir.path().to_path_buf())] {
            let app = static_ui(ui);
            let (status, headers, body) = send(&app, Method::GET, "/").await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(header_of(&headers, header::CONTENT_TYPE).starts_with("text/plain"));
            assert_eq!(body, "UI has not been built yet. Run: npm run build:ui");
        }
    }

    #[tokio::test]
    async fn head_is_served_like_get() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, _) = send(&app, Method::HEAD, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(header_of(&headers, header::CONTENT_TYPE).starts_with("text/html"));
    }

    #[tokio::test]
    async fn traversal_never_leaves_the_build() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let attempts = [
            "/../secret.txt",
            "/%2e%2e/secret.txt",
            "/..%2fsecret.txt",
            "/%2e%2e%2fsecret.txt",
            "/%2e%2e%5csecret.txt",
            "/assets/..%2f..%2fsecret.txt",
            "/assets/..%5c..%5csecret.txt",
            "/%00",
            "/robots.txt%00.html",
        ];
        for uri in attempts {
            let (status, _, body) = send(&app, Method::GET, uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            assert!(!body.contains("TOP SECRET"), "{uri}");
        }
    }

    #[tokio::test]
    async fn other_methods_are_unmatched_like_express() {
        let (_dir, ui) = fixture();
        let app = static_ui(Some(ui));
        let (status, headers, body) = send(&app, Method::POST, "/robots.txt").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(header_of(&headers, header::CONTENT_TYPE).starts_with("text/html"));
        assert!(body.contains("<pre>Cannot POST /robots.txt</pre>"));
    }

    #[test]
    fn segment_split_accepts_plain_paths() {
        assert_eq!(decoded_segments("/").unwrap(), Vec::<String>::new());
        assert_eq!(
            decoded_segments("/a%20b/c.js").unwrap(),
            vec!["a b".to_string(), "c.js".to_string()]
        );
        assert!(decoded_segments("/a/../b").is_none());
        assert!(decoded_segments("/%ZZ").is_none());
    }
}
