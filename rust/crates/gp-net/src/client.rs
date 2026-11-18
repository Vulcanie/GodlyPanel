//! The guarded client: every request goes through the same hop loop, so every redirect is checked like the first request.

use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue, LOCATION, RETRY_AFTER};
use reqwest::{redirect, StatusCode, Url};
use serde::de::DeserializeOwned;

use crate::error::NetError;
use crate::guard::{Policy, Resolver, SystemResolver, Target};

const MAX_REDIRECTS: usize = 5;
const MAX_BACKOFF: Duration = Duration::from_secs(10);
const DEFAULT_MAX_ATTEMPTS: u32 = 3;
const DEFAULT_RETRY_BASE: Duration = Duration::from_millis(250);
const DEFAULT_RETRY_AFTER_CAP: Duration = Duration::from_secs(30);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_DOWNLOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;
const DEFAULT_API_MAX_BYTES: u64 = 5 * 1024 * 1024;
const DEFAULT_USER_AGENT: &str = "GodlyPanel";

/// Settings for a [`Client`]. Every value has a default; the defaults are the panel's policy.
pub struct ClientBuilder {
    allow_http_loopback: bool,
    allowed_hosts: Vec<String>,
    resolver: Arc<dyn Resolver>,
    max_attempts: u32,
    retry_base: Duration,
    retry_after_cap: Duration,
    connect_timeout: Duration,
    read_timeout: Duration,
    download_timeout: Duration,
    api_timeout: Duration,
    download_max_bytes: u64,
    api_max_bytes: u64,
    user_agent: String,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            allow_http_loopback: false,
            allowed_hosts: Vec::new(),
            resolver: Arc::new(SystemResolver),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            retry_base: DEFAULT_RETRY_BASE,
            retry_after_cap: DEFAULT_RETRY_AFTER_CAP,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            download_timeout: DEFAULT_DOWNLOAD_TIMEOUT,
            api_timeout: DEFAULT_API_TIMEOUT,
            download_max_bytes: DEFAULT_DOWNLOAD_MAX_BYTES,
            api_max_bytes: DEFAULT_API_MAX_BYTES,
            user_agent: DEFAULT_USER_AGENT.to_owned(),
        }
    }
}

impl ClientBuilder {
    /// Test-only: allow plain http, and only to the exact loopback addresses 127.0.0.1 and ::1.
    pub fn allow_http_loopback(mut self, allow: bool) -> Self {
        self.allow_http_loopback = allow;
        self
    }

    /// Only these hosts may be requested. A host matches an entry when it equals it or ends in ".<entry>".
    pub fn allow_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.allowed_hosts = hosts
            .into_iter()
            .map(|h| h.as_ref().to_ascii_lowercase())
            .collect();
        self
    }

    /// Replaces the system resolver. Every name is looked up through this once per hop and the answer is pinned.
    pub fn resolver<R: Resolver + 'static>(mut self, resolver: R) -> Self {
        self.resolver = Arc::new(resolver);
        self
    }

    /// Total attempts for a request that fails with a connect error, 5xx or 429. Default 3.
    pub fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// The first backoff; each later wait doubles it, up to 10 s, with jitter. Default 250 ms.
    pub fn retry_base_delay(mut self, delay: Duration) -> Self {
        self.retry_base = delay;
        self
    }

    /// The longest a Retry-After header may make the client wait. Default 30 s.
    pub fn retry_after_cap(mut self, cap: Duration) -> Self {
        self.retry_after_cap = cap;
        self
    }

    /// Time allowed to make the connection. Default 15 s.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Longest silence allowed while reading. Default 60 s.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self
    }

    /// Longest a download may take in total. Default 30 minutes.
    pub fn download_timeout(mut self, timeout: Duration) -> Self {
        self.download_timeout = timeout;
        self
    }

    /// Longest an API call may take in total. Default 20 s.
    pub fn api_timeout(mut self, timeout: Duration) -> Self {
        self.api_timeout = timeout;
        self
    }

    /// Byte cap for downloads when the call gives none. Default 512 MiB.
    pub fn download_max_bytes(mut self, bytes: u64) -> Self {
        self.download_max_bytes = bytes;
        self
    }

    /// Byte cap for `get_json` bodies. Default 5 MiB.
    pub fn api_max_bytes(mut self, bytes: u64) -> Self {
        self.api_max_bytes = bytes;
        self
    }

    /// The User-Agent header. Default "GodlyPanel".
    pub fn user_agent(mut self, agent: impl Into<String>) -> Self {
        self.user_agent = agent.into();
        self
    }

    /// Finishes the client. Nothing here can fail; errors come from requests.
    pub fn build(self) -> Client {
        let policy = Policy {
            allow_http_loopback: self.allow_http_loopback,
            allowed_hosts: Arc::new(self.allowed_hosts),
            resolver: self.resolver,
        };
        Client {
            inner: Arc::new(Inner {
                policy,
                max_attempts: self.max_attempts,
                retry_base: self.retry_base,
                retry_after_cap: self.retry_after_cap,
                connect_timeout: self.connect_timeout,
                read_timeout: self.read_timeout,
                download_timeout: self.download_timeout,
                api_timeout: self.api_timeout,
                download_max_bytes: self.download_max_bytes,
                api_max_bytes: self.api_max_bytes,
                user_agent: self.user_agent,
            }),
        }
    }
}

struct Inner {
    policy: Policy,
    max_attempts: u32,
    retry_base: Duration,
    retry_after_cap: Duration,
    connect_timeout: Duration,
    read_timeout: Duration,
    download_timeout: Duration,
    api_timeout: Duration,
    download_max_bytes: u64,
    api_max_bytes: u64,
    user_agent: String,
}

/// The guarded HTTPS client. Cheap to clone; clones share settings.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

/// Which kind of request is being made: it decides the total time limit.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Download,
    Api,
}

impl Client {
    /// Starts a builder with the panel's defaults.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// GET a JSON document. The body is capped at the API limit (5 MiB by default). `headers` are sent to the URL's
    /// host only, never to a host a redirect moves the request to.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<T, NetError> {
        let mut resp = self.send(url, Kind::Api, headers).await?;
        let body = read_capped(&mut resp, self.inner.api_max_bytes).await?;
        serde_json::from_slice(&body).map_err(|e| NetError::Body(e.to_string()))
    }

    /// Sends a request through the hop loop and retry policy and returns the successful response, unread.
    pub(crate) async fn send(
        &self,
        url: &str,
        kind: Kind,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response, NetError> {
        let start = Url::parse(url).map_err(|_| NetError::InvalidUrl(url.to_owned()))?;
        let headers = parse_headers(headers)?;
        let inner = &self.inner;
        let mut attempt: u32 = 1;
        loop {
            let last = attempt >= inner.max_attempts;
            match self.send_once(&start, kind, &headers).await {
                Ok(resp) => {
                    let status = resp.status();
                    if is_retryable_status(status) && !last {
                        let wait = retry_after(
                            resp.headers()
                                .get(RETRY_AFTER)
                                .and_then(|v| v.to_str().ok()),
                            inner.retry_after_cap,
                        )
                        .unwrap_or_else(|| backoff_delay(inner.retry_base, attempt));
                        drop(resp);
                        tokio::time::sleep(wait).await;
                        attempt += 1;
                        continue;
                    }
                    if status.is_success() {
                        return Ok(resp);
                    }
                    return Err(NetError::HttpStatus(status.as_u16()));
                }
                Err(e) if e.is_retryable() && !last => {
                    tokio::time::sleep(backoff_delay(inner.retry_base, attempt)).await;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// One pass over the redirect chain. Each hop is checked in full, then requested with a client pinned to the checked
    /// addresses. Redirects are never followed by reqwest itself.
    async fn send_once(
        &self,
        start: &Url,
        kind: Kind,
        headers: &[(HeaderName, HeaderValue)],
    ) -> Result<reqwest::Response, NetError> {
        let mut current = start.clone();
        let mut hops = 0usize;
        loop {
            let target = self.inner.policy.check(&current).await?;
            let http = self.pinned_client(&target, kind)?;
            let mut req = http.get(target.url.clone());
            if target.url.host_str() == start.host_str() {
                for (name, value) in headers {
                    req = req.header(name.clone(), value.clone());
                }
            }
            let resp = req.send().await.map_err(map_send_error)?;
            let status = resp.status();
            if !is_redirect(status) {
                return Ok(resp);
            }
            let next = match resp.headers().get(LOCATION) {
                None => return Ok(resp),
                Some(value) => value
                    .to_str()
                    .map(str::to_owned)
                    .map_err(|_| NetError::BadRedirect)?,
            };
            if hops >= MAX_REDIRECTS {
                return Err(NetError::TooManyRedirects);
            }
            hops += 1;
            current = target.url.join(&next).map_err(|_| NetError::BadRedirect)?;
        }
    }

    /// A reqwest client for one hop: no proxy (a proxy would resolve the name again), no redirects, pinned addresses,
    /// the timeouts for this kind of request.
    fn pinned_client(&self, target: &Target, kind: Kind) -> Result<reqwest::Client, NetError> {
        let total = match kind {
            Kind::Download => self.inner.download_timeout,
            Kind::Api => self.inner.api_timeout,
        };
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .https_only(target.url.scheme() == "https")
            .user_agent(self.inner.user_agent.as_str())
            .connect_timeout(self.inner.connect_timeout)
            .read_timeout(self.inner.read_timeout)
            .timeout(total);
        if let Some(ips) = &target.pinned {
            let addrs: Vec<SocketAddr> = ips
                .iter()
                .map(|ip| SocketAddr::new(*ip, target.port))
                .collect();
            builder = builder.resolve_to_addrs(&target.host, &addrs);
        }
        builder
            .build()
            .map_err(|e| NetError::Build(e.without_url().to_string()))
    }

    pub(crate) fn download_max_bytes(&self) -> u64 {
        self.inner.download_max_bytes
    }
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn parse_headers(headers: &[(&str, &str)]) -> Result<Vec<(HeaderName, HeaderValue)>, NetError> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| NetError::BadOption(format!("header name {name} is not valid")))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| NetError::BadOption(format!("value of header {name} is not valid")))?;
            Ok((name, value))
        })
        .collect()
}

/// Retry-After as a number of seconds, capped. HTTP-date values are not read, so they fall back to the backoff.
fn retry_after(value: Option<&str>, cap: Duration) -> Option<Duration> {
    let secs: u64 = value?.trim().parse().ok()?;
    Some(Duration::from_secs(secs).min(cap))
}

/// Exponential backoff for `attempt` (1 for the first wait), with jitter between half and the full delay.
pub(crate) fn backoff_delay(base: Duration, attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(10);
    let full = base.saturating_mul(1u32 << shift).min(MAX_BACKOFF);
    let half_ms = u64::try_from(full.as_millis() / 2).unwrap_or(u64::MAX);
    let jitter = if half_ms == 0 {
        0
    } else {
        random_u64() % (half_ms + 1)
    };
    full / 2 + Duration::from_millis(jitter)
}

/// A random number from the standard library's per-process hash keys. Only used for jitter and temp file names.
pub(crate) fn random_u64() -> u64 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    hasher.finish()
}

fn map_send_error(err: reqwest::Error) -> NetError {
    let (connect, timeout) = (err.is_connect(), err.is_timeout());
    let text = err.without_url().to_string();
    if connect {
        NetError::Connect(text)
    } else if timeout {
        NetError::Timeout
    } else {
        NetError::Transport(text)
    }
}

pub(crate) fn map_body_error(err: reqwest::Error) -> NetError {
    if err.is_timeout() {
        NetError::Timeout
    } else {
        NetError::Body(err.without_url().to_string())
    }
}

/// Refuses a response whose Content-Length is already over the cap, before any of the body is read.
pub(crate) fn check_declared_length(resp: &reqwest::Response, limit: u64) -> Result<(), NetError> {
    match resp.content_length() {
        Some(len) if len > limit => Err(NetError::TooLarge { limit }),
        _ => Ok(()),
    }
}

/// Reads a whole body, stopping as soon as it passes the cap, whether or not Content-Length was sent.
async fn read_capped(resp: &mut reqwest::Response, limit: u64) -> Result<Vec<u8>, NetError> {
    check_declared_length(resp, limit)?;
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(map_body_error)? {
        if (out.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(NetError::TooLarge { limit });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_is_read_in_seconds_and_capped() {
        let cap = Duration::from_secs(30);
        assert_eq!(retry_after(Some("5"), cap), Some(Duration::from_secs(5)));
        assert_eq!(retry_after(Some(" 0 "), cap), Some(Duration::ZERO));
        assert_eq!(retry_after(Some("3600"), cap), Some(cap));
        assert_eq!(
            retry_after(Some("Wed, 21 Oct 2026 07:28:00 GMT"), cap),
            None
        );
        assert_eq!(retry_after(None, cap), None);
    }

    #[test]
    fn backoff_grows_stays_under_the_cap_and_jitters_within_half_to_full() {
        let base = Duration::from_millis(100);
        for _ in 0..50 {
            let first = backoff_delay(base, 1);
            assert!(
                first >= Duration::from_millis(50) && first <= Duration::from_millis(100),
                "{first:?}"
            );
            let third = backoff_delay(base, 3);
            assert!(
                third >= Duration::from_millis(200) && third <= Duration::from_millis(400),
                "{third:?}"
            );
            let late = backoff_delay(base, 30);
            assert!(late <= MAX_BACKOFF, "{late:?}");
        }
    }

    #[test]
    fn header_values_that_are_not_valid_are_refused() {
        assert!(parse_headers(&[("X-Ok", "fine")]).is_ok());
        assert!(matches!(
            parse_headers(&[("bad name", "v")]),
            Err(NetError::BadOption(_))
        ));
        assert!(matches!(
            parse_headers(&[("X-Ok", "line\nbreak")]),
            Err(NetError::BadOption(_))
        ));
    }

    #[test]
    fn retryable_statuses_are_429_and_5xx_only() {
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_retryable_status(StatusCode::BAD_GATEWAY));
        assert!(!is_retryable_status(StatusCode::NOT_FOUND));
        assert!(!is_retryable_status(StatusCode::FORBIDDEN));
    }
}
