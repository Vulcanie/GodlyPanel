#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The guarded client against local stub servers on ephemeral loopback ports. The stubs run with plain http, which
//! the client only allows in its loopback test mode, and every hop is still checked.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::Path as AxPath;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use gp_net::{Client, DownloadOpts, NetError, ResolveFuture, Resolver};
use sha2::{Digest, Sha256};

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    spawn_on(listener, app);
    addr
}

fn spawn_on(listener: tokio::net::TcpListener, app: Router) {
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
}

fn loopback_client() -> gp_net::ClientBuilder {
    Client::builder()
        .allow_http_loopback(true)
        .retry_base_delay(Duration::from_millis(1))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Lists what is in a folder, so tests can prove no partial file was left behind.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A resolver that answers from a fixed table. A name missing from the table does not resolve.
struct MapResolver(HashMap<String, Vec<IpAddr>>);

impl Resolver for MapResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        let found = self.0.get(host).cloned();
        Box::pin(async move {
            found.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such host"))
        })
    }
}

/// A resolver that gives its answers in order and counts how often it was asked. The last answer repeats.
struct Sequence {
    answers: Mutex<VecDeque<Vec<IpAddr>>>,
    calls: AtomicUsize,
}

/// Shares a [`Sequence`] between the client and the test, so the test can read the call count afterwards.
struct Shared(Arc<Sequence>);

impl Resolver for Shared {
    fn resolve<'a>(&'a self, _host: &'a str) -> ResolveFuture<'a> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        let next = {
            let mut q = self.0.answers.lock().unwrap();
            if q.len() > 1 {
                q.pop_front()
            } else {
                q.front().cloned()
            }
        };
        Box::pin(async move { Ok(next.unwrap_or_default()) })
    }
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

// ---- downloads ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn download_with_matching_sha256_is_written() {
    let body = b"hello, mod file\n".to_vec();
    let app = Router::new().route(
        "/file",
        get({
            let body = body.clone();
            move || async move { body.clone() }
        }),
    );
    let addr = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("mod.zip");
    let client = loopback_client().build();

    let done = client
        .download_to_file(
            &format!("http://{addr}/file"),
            &dest,
            DownloadOpts {
                sha256: Some(sha256_hex(&body).to_uppercase()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(done.bytes, body.len() as u64);
    assert_eq!(done.sha256, sha256_hex(&body));
    assert_eq!(std::fs::read(&dest).unwrap(), body);
    assert_eq!(entries(dir.path()), vec!["mod.zip".to_string()]);
}

#[tokio::test]
async fn download_reports_progress_and_checks_sha1_and_md5() {
    use md5::Md5;
    use sha1::Sha1;
    let body = b"progress body".to_vec();
    let addr = serve(Router::new().route(
        "/p",
        get({
            let body = body.clone();
            move || async move { body.clone() }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let sha1: String = Sha1::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let md5: String = Md5::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let progress = {
        let seen = seen.clone();
        Box::new(move |n: u64| seen.store(n as usize, Ordering::SeqCst))
            as Box<dyn Fn(u64) + Send + Sync>
    };

    let done = loopback_client()
        .build()
        .download_to_file(
            &format!("http://{addr}/p"),
            &dir.path().join("p.bin"),
            DownloadOpts {
                sha1: Some(sha1),
                md5: Some(md5),
                progress_cb: Some(progress),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(done.bytes, body.len() as u64);
    assert_eq!(seen.load(Ordering::SeqCst), body.len());
}

#[tokio::test]
async fn checksum_mismatch_removes_the_partial_file() {
    let addr = serve(Router::new().route("/f", get(|| async { "not the expected bytes" }))).await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("f.bin");

    let err = loopback_client()
        .build()
        .download_to_file(
            &format!("http://{addr}/f"),
            &dest,
            DownloadOpts {
                sha256: Some("0".repeat(64)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "checksum_mismatch");
    assert!(
        entries(dir.path()).is_empty(),
        "left behind: {:?}",
        entries(dir.path())
    );
}

#[tokio::test]
async fn content_length_over_the_cap_aborts_before_the_body() {
    let big = vec![7u8; 2000];
    let addr = serve(Router::new().route(
        "/big",
        get(move || {
            let big = big.clone();
            async move { big }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();

    let err = loopback_client()
        .build()
        .download_to_file(
            &format!("http://{addr}/big"),
            &dir.path().join("big.bin"),
            DownloadOpts {
                max_bytes: Some(1000),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "too_large");
    assert!(entries(dir.path()).is_empty());
}

#[tokio::test]
async fn chunked_body_over_the_cap_aborts_without_content_length() {
    let app = Router::new().route(
        "/chunked",
        get(|| async {
            let chunks: Vec<Result<Bytes, std::io::Error>> =
                (0..10).map(|_| Ok(Bytes::from(vec![1u8; 300]))).collect();
            Response::new(Body::from_stream(futures_util::stream::iter(chunks)))
        }),
    );
    let addr = serve(app).await;
    let dir = tempfile::tempdir().unwrap();

    let err = loopback_client()
        .build()
        .download_to_file(
            &format!("http://{addr}/chunked"),
            &dir.path().join("c.bin"),
            DownloadOpts {
                max_bytes: Some(1000),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "too_large");
    assert!(
        entries(dir.path()).is_empty(),
        "left behind: {:?}",
        entries(dir.path())
    );
}

#[tokio::test]
async fn bad_checksum_text_is_refused_before_any_request() {
    let dir = tempfile::tempdir().unwrap();
    let err = loopback_client()
        .build()
        .download_to_file(
            "http://127.0.0.1:1/never",
            &dir.path().join("x"),
            DownloadOpts {
                sha256: Some("abc".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_option");
    assert!(entries(dir.path()).is_empty());
}

// ---- redirects ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn redirect_to_a_private_address_is_refused_at_the_hop() {
    let app = Router::new().route(
        "/go",
        get(|| async {
            (
                StatusCode::FOUND,
                [(header::LOCATION, "http://10.0.0.1/secret")],
            )
        }),
    );
    let addr = serve(app).await;
    let err = loopback_client()
        .build()
        .get_json::<serde_json::Value>(&format!("http://{addr}/go"), &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "blocked_address");
}

#[tokio::test]
async fn redirect_to_loopback_over_https_or_mapped_ipv6_is_refused() {
    for target in [
        "https://127.0.0.1:9/x",
        "http://[::ffff:127.0.0.1]:9/x",
        "http://[::ffff:10.0.0.1]/x",
    ] {
        let location = target.to_owned();
        let app = Router::new().route(
            "/go",
            get(move || {
                let location = location.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, location)]) }
            }),
        );
        let addr = serve(app).await;
        let err = loopback_client()
            .build()
            .get_json::<serde_json::Value>(&format!("http://{addr}/go"), &[])
            .await
            .unwrap_err();
        assert_eq!(err.code(), "blocked_address", "{target}");
    }
}

#[tokio::test]
async fn redirect_to_a_scheme_other_than_https_or_loopback_http_is_refused() {
    let app = Router::new().route(
        "/go",
        get(|| async {
            (
                StatusCode::FOUND,
                [(header::LOCATION, "ftp://example.test/x")],
            )
        }),
    );
    let addr = serve(app).await;
    let err = loopback_client()
        .build()
        .get_json::<serde_json::Value>(&format!("http://{addr}/go"), &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "blocked_scheme");
}

#[tokio::test]
async fn redirect_chain_of_five_is_followed_and_six_is_refused() {
    let app = Router::new().route(
        "/chain/{n}",
        get(|AxPath(n): AxPath<u32>| async move {
            if n == 0 {
                (StatusCode::OK, "done").into_response()
            } else {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, format!("/chain/{}", n - 1))],
                )
                    .into_response()
            }
        }),
    );
    let addr = serve(app).await;
    let client = loopback_client().build();

    // Five redirects reach the final 200, whose body ("done") is not JSON, so the call fails at the body, not the chain.
    let five = client
        .get_json::<serde_json::Value>(&format!("http://{addr}/chain/5"), &[])
        .await
        .unwrap_err();
    assert_eq!(five.code(), "bad_body", "five hops reach the final answer");

    // A sixth redirect is refused.
    let six = client
        .get_json::<serde_json::Value>(&format!("http://{addr}/chain/6"), &[])
        .await
        .unwrap_err();
    assert_eq!(six.code(), "too_many_redirects");
}

#[tokio::test]
async fn redirect_to_another_allowed_host_is_followed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new()
        .route(
            "/go",
            get(move || async move {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, format!("http://beta.test:{port}/landed"))],
                )
            }),
        )
        .route("/landed", get(|| async { "{\"ok\":true}" }));
    spawn_on(listener, app);
    let resolver = MapResolver(HashMap::from([
        ("alpha.test".to_owned(), vec![ip("127.0.0.1")]),
        ("beta.test".to_owned(), vec![ip("127.0.0.1")]),
    ]));
    let client = loopback_client()
        .allow_hosts(["alpha.test", "beta.test"])
        .resolver(resolver)
        .build();

    let body: serde_json::Value = client
        .get_json(&format!("http://alpha.test:{port}/go"), &[])
        .await
        .unwrap();
    assert_eq!(body["ok"], true);
}

#[tokio::test]
async fn redirect_to_a_host_off_the_allow_list_is_refused() {
    let app = Router::new().route(
        "/go",
        get(|| async {
            (
                StatusCode::FOUND,
                [(header::LOCATION, "http://evil.test/x")],
            )
        }),
    );
    let addr = serve(app).await;
    let resolver = MapResolver(HashMap::from([(
        "alpha.test".to_owned(),
        vec![ip("127.0.0.1")],
    )]));
    let client = loopback_client()
        .allow_hosts(["alpha.test"])
        .resolver(resolver)
        .build();
    let err = client
        .get_json::<serde_json::Value>(&format!("http://alpha.test:{}/go", addr.port()), &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "blocked_host");
}

// ---- retries ------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_503_is_retried_and_then_succeeds() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/api",
        get({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        (StatusCode::SERVICE_UNAVAILABLE, "busy").into_response()
                    } else {
                        "{\"n\":1}".into_response()
                    }
                }
            }
        }),
    );
    let addr = serve(app).await;
    let body: serde_json::Value = loopback_client()
        .build()
        .get_json(&format!("http://{addr}/api"), &[])
        .await
        .unwrap();
    assert_eq!(body["n"], 1);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_429_with_retry_after_waits_then_succeeds() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/api",
        get({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [(header::RETRY_AFTER, "1")],
                            "slow down",
                        )
                            .into_response()
                    } else {
                        "{}".into_response()
                    }
                }
            }
        }),
    );
    let addr = serve(app).await;
    let started = Instant::now();
    let _: serde_json::Value = loopback_client()
        .build()
        .get_json(&format!("http://{addr}/api"), &[])
        .await
        .unwrap();
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "waited {:?}",
        started.elapsed()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_404_is_not_retried() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/missing",
        get({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NOT_FOUND
                }
            }
        }),
    );
    let addr = serve(app).await;
    let err = loopback_client()
        .build()
        .get_json::<serde_json::Value>(&format!("http://{addr}/missing"), &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "http_status");
    assert_eq!(err.status(), Some(404));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persistent_500_gives_up_after_the_attempt_limit() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/down",
        get({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }
        }),
    );
    let addr = serve(app).await;
    let err = loopback_client()
        .max_attempts(2)
        .build()
        .get_json::<serde_json::Value>(&format!("http://{addr}/down"), &[])
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(500));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_refused_connection_is_a_connect_error_after_retries() {
    // Bind and drop a listener so the port is closed.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let err = loopback_client()
        .max_attempts(2)
        .build()
        .get_json::<serde_json::Value>(&format!("http://127.0.0.1:{port}/x"), &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "connect_failed");
}

// ---- JSON and caps -----------------------------------------------------------------------------------------------

#[tokio::test]
async fn get_json_reads_a_small_document_and_refuses_a_large_one() {
    let app = Router::new()
        .route("/small", get(|| async { "{\"name\":\"ok\"}" }))
        .route(
            "/large",
            get(|| async { format!("{{\"pad\":\"{}\"}}", "x".repeat(4000)) }),
        );
    let addr = serve(app).await;
    let client = loopback_client().api_max_bytes(1000).build();

    let small: serde_json::Value = client
        .get_json(&format!("http://{addr}/small"), &[])
        .await
        .unwrap();
    assert_eq!(small["name"], "ok");
    let large = client
        .get_json::<serde_json::Value>(&format!("http://{addr}/large"), &[])
        .await
        .unwrap_err();
    assert_eq!(large.code(), "too_large");
}

#[tokio::test]
async fn request_headers_reach_the_host_they_were_given_for() {
    let app = Router::new().route(
        "/auth",
        get(|headers: axum::http::HeaderMap| async move {
            let key = headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            format!("{{\"key\":\"{key}\"}}")
        }),
    );
    let addr = serve(app).await;
    let body: serde_json::Value = loopback_client()
        .build()
        .get_json(&format!("http://{addr}/auth"), &[("x-api-key", "k-123")])
        .await
        .unwrap();
    assert_eq!(body["key"], "k-123");
}

// ---- address and URL policy --------------------------------------------------------------------------------------

#[tokio::test]
async fn literal_private_addresses_and_plain_http_are_refused_without_a_request() {
    let client = Client::builder().build();
    assert_eq!(
        client
            .get_json::<serde_json::Value>("https://10.0.0.1/x", &[])
            .await
            .unwrap_err()
            .code(),
        "blocked_address"
    );
    assert_eq!(
        client
            .get_json::<serde_json::Value>("https://[fd00:ec2::254]/x", &[])
            .await
            .unwrap_err()
            .code(),
        "blocked_address"
    );
    assert_eq!(
        client
            .get_json::<serde_json::Value>("https://[::ffff:10.0.0.1]/x", &[])
            .await
            .unwrap_err()
            .code(),
        "blocked_address"
    );
    assert_eq!(
        client
            .get_json::<serde_json::Value>("http://127.0.0.1:9/x", &[])
            .await
            .unwrap_err()
            .code(),
        "blocked_scheme"
    );
}

#[tokio::test]
async fn user_info_and_unusual_ports_are_refused() {
    let client = Client::builder().build();
    assert_eq!(
        client
            .get_json::<serde_json::Value>("https://user:pw@example.test/x", &[])
            .await
            .unwrap_err()
            .code(),
        "blocked_url"
    );
    assert_eq!(
        client
            .get_json::<serde_json::Value>("https://example.test:8443/x", &[])
            .await
            .unwrap_err()
            .code(),
        "blocked_url"
    );
}

#[tokio::test]
async fn a_name_that_resolves_to_a_private_address_is_refused() {
    let resolver = MapResolver(HashMap::from([(
        "intranet.test".to_owned(),
        vec![ip("192.168.1.10")],
    )]));
    let client = Client::builder().resolver(resolver).build();
    let err = client
        .get_json::<serde_json::Value>("https://intranet.test/x", &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "blocked_address");
}

#[tokio::test]
async fn one_private_answer_among_public_ones_refuses_the_name() {
    let resolver = MapResolver(HashMap::from([(
        "mixed.test".to_owned(),
        vec![ip("93.184.216.34"), ip("10.1.2.3")],
    )]));
    let client = Client::builder().resolver(resolver).build();
    let err = client
        .get_json::<serde_json::Value>("https://mixed.test/x", &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "blocked_address");
}

#[tokio::test]
async fn allow_list_is_an_exact_host_match() {
    // As netGuard.js: only the listed names, not their subdomains or look-alikes.
    let resolver = MapResolver(HashMap::from([
        ("cdn.modrinth.com".to_owned(), vec![ip("93.184.216.34")]),
        ("evilmodrinth.com".to_owned(), vec![ip("93.184.216.34")]),
    ]));
    let client = Client::builder()
        .allow_hosts(["modrinth.com"])
        .resolver(resolver)
        .build();
    for host in ["cdn.modrinth.com", "evilmodrinth.com"] {
        let err = client
            .get_json::<serde_json::Value>(&format!("https://{host}/x"), &[])
            .await
            .unwrap_err();
        assert_eq!(err.code(), "blocked_host", "{host}");
    }
}

#[tokio::test]
async fn a_name_that_does_not_resolve_is_dns_failed() {
    let client = Client::builder()
        .resolver(MapResolver(HashMap::new()))
        .build();
    let err = client
        .get_json::<serde_json::Value>("https://nowhere.test/x", &[])
        .await
        .unwrap_err();
    assert_eq!(err.code(), "dns_failed");
}

/// The pinned address is the one the connection uses. The first lookup gives a public address, which is checked and pinned;
/// the second lookup would give loopback, where the stub server is. A request that reached the stub would prove a second lookup.
#[tokio::test]
async fn the_checked_address_is_pinned_and_not_looked_up_again() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/x",
        get({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    "{}"
                }
            }
        }),
    );
    let addr = serve(app).await;
    let resolver = Arc::new(Sequence {
        answers: Mutex::new(VecDeque::from(vec![
            vec![ip("93.184.216.34")],
            vec![ip("127.0.0.1")],
        ])),
        calls: AtomicUsize::new(0),
    });
    let client = loopback_client()
        .connect_timeout(Duration::from_millis(300))
        .max_attempts(1)
        .resolver(Shared(resolver.clone()))
        .build();

    let err = client
        .get_json::<serde_json::Value>(&format!("http://rebind.test:{}/x", addr.port()), &[])
        .await
        .unwrap_err();

    assert!(
        matches!(err, NetError::Connect(_) | NetError::Timeout),
        "got {err:?}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "the stub was reached, so the name was looked up again"
    );
    assert_eq!(
        resolver.calls.load(Ordering::SeqCst),
        1,
        "the name must be resolved once per hop"
    );
}
