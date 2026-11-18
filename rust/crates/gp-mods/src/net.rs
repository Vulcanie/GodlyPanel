//! The only way the mod code reaches the network: gp-net's guarded client, built per call with the host list of that call.
//!
//! API calls are allowed on their own API host only, so a redirect to any other host is refused by the guard. Downloads are
//! allowed on the provider's file hosts. Retries, backoff, timeouts, size caps and checksums all come from gp-net; the one
//! check gp-net does not do (SHA-512, which Modrinth publishes) is made here on the finished file.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use gp_net::{Client, DownloadOpts, NetError, ResolveFuture, Resolver};
use serde_json::Value;
use sha2::{Digest, Sha512};

use crate::context::Ctx;
use crate::error::ModError;
use crate::util::hex;

/// The one refusal every guard failure gets, so a caller can't tell which rule stopped it.
pub(crate) const REFUSAL: &str = "That address isn't one the panel will download from.";
/// The default download cap, 512 MiB.
pub(crate) const DEFAULT_MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

/// Hands the client a resolver the caller owns (tests inject one through `NetPolicy`).
struct SharedResolver(Arc<dyn Resolver>);

impl Resolver for SharedResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        self.0.resolve(host)
    }
}

/// Which provider a failed API call belongs to, for the messages it gives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Failure {
    /// The code for a failed call, e.g. `modrinth_failed`.
    pub code: &'static str,
    /// The provider's name as it reads in a message, e.g. `Modrinth`.
    pub label: &'static str,
    /// True for an API that answers 401 and 403 for a bad key (CurseForge).
    pub auth: bool,
}

fn builder(ctx: &Ctx, hosts: Vec<String>) -> Client {
    let mut hosts = hosts;
    if ctx.net.allow_http_loopback {
        // The loopback test mode also lets a stand-in on this machine answer, as the Node guard does.
        hosts.push("127.0.0.1".to_owned());
    }
    let mut b = Client::builder()
        .allow_http_loopback(ctx.net.allow_http_loopback)
        .allow_hosts(&hosts)
        .download_max_bytes(ctx.max_download_bytes.unwrap_or(DEFAULT_MAX_DOWNLOAD));
    if let Some(resolver) = &ctx.net.resolver {
        b = b.resolver(SharedResolver(Arc::clone(resolver)));
    }
    b.build()
}

/// The host a base address names, lower-case. An address with no host is a configuration error.
pub(crate) fn host_of(base: &str) -> Result<String, ModError> {
    url::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .ok_or_else(|| ModError::new("bad_endpoint", 500, "The mod service address isn't valid."))
}

/// A client for one API: it may only ask that API's own host (or the test host, when the caller set one).
pub(crate) fn api_client(ctx: &Ctx, base: &str) -> Result<Client, ModError> {
    let hosts = match &ctx.net.hosts {
        Some(hosts) => hosts.clone(),
        None => vec![host_of(base)?],
    };
    Ok(builder(ctx, hosts))
}

/// A client for downloads from a provider's file hosts (or the test host, when the caller set one).
pub(crate) fn download_client(ctx: &Ctx, provider_hosts: &[String]) -> Client {
    let hosts = ctx
        .net
        .hosts
        .clone()
        .unwrap_or_else(|| provider_hosts.to_vec());
    builder(ctx, hosts)
}

/// Maps a failed request to the mod error for that provider. Guard refusals all read the same.
pub(crate) fn map_net(err: NetError, fail: Failure) -> ModError {
    match err {
        NetError::BlockedScheme(_)
        | NetError::BlockedUrl(_)
        | NetError::BlockedHost(_)
        | NetError::BlockedAddress(_)
        | NetError::DnsFailed(_) => ModError::new("refused", 400, REFUSAL),
        NetError::TooLarge { .. } => ModError::new(
            fail.code,
            502,
            format!(
                "{}'s answer is bigger than the panel reads, so it was refused.",
                fail.label
            ),
        ),
        NetError::Body(_) => ModError::new(
            fail.code,
            502,
            format!("{} sent a reply that isn't JSON.", fail.label),
        ),
        NetError::HttpStatus(status) => {
            ModError::new(fail.code, 502, format!("{} answered {status}.", fail.label))
        }
        _ => ModError::new(
            fail.code,
            502,
            format!(
                "{} couldn't be reached, or it sent a redirect the panel won't follow.",
                fail.label
            ),
        ),
    }
}

/// A GET of a JSON answer. `not_found` is the message for a 404. Headers go to the request's own host only.
pub(crate) async fn api_json(
    client: &Client,
    url: &str,
    headers: &[(&str, &str)],
    not_found: &str,
    fail: Failure,
) -> Result<Value, ModError> {
    match client.get_json::<Value>(url, headers).await {
        Ok(value) => Ok(value),
        Err(NetError::HttpStatus(404)) => Err(ModError::new("not_found", 404, not_found)),
        Err(NetError::HttpStatus(status)) if fail.auth && (status == 401 || status == 403) => {
            Err(ModError::bad(
                "needs_api_key",
                format!("{} refused the API key. Check it in Settings.", fail.label),
            ))
        }
        Err(err) => Err(map_net(err, fail)),
    }
}

/// What a download must be. Checksums are checked when given; `size` is checked when it is above zero.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Expect<'a> {
    pub sha256: Option<&'a str>,
    pub sha1: Option<&'a str>,
    pub sha512: Option<&'a str>,
    pub size: Option<u64>,
    /// The cap for this download, in bytes.
    pub max_bytes: u64,
    /// Where the checksum came from, for the message (e.g. "Modrinth listing").
    pub source: &'a str,
}

/// Downloads `url` to `dest` and checks it. On any failure `dest` is not left behind.
pub(crate) async fn download(
    client: &Client,
    url: &str,
    dest: &Path,
    expect: Expect<'_>,
) -> Result<u64, ModError> {
    let opts = DownloadOpts {
        max_bytes: Some(expect.max_bytes),
        sha256: expect.sha256.map(str::to_owned),
        sha1: expect.sha1.map(str::to_owned),
        ..DownloadOpts::default()
    };
    let done = client
        .download_to_file(url, dest, opts)
        .await
        .map_err(|err| download_failure(err, expect.source))?;
    if let Some(size) = expect.size.filter(|s| *s > 0) {
        if done.bytes != size {
            let _ = std::fs::remove_file(dest);
            return Err(ModError::new(
                "download_failed",
                502,
                format!(
                    "The download is {} bytes but should be {size}, so it was deleted.",
                    done.bytes
                ),
            ));
        }
    }
    if let Some(want) = expect.sha512 {
        let got =
            sha512_of(dest).map_err(|_| ModError::new("io", 500, "That file operation failed."))?;
        if !got.eq_ignore_ascii_case(want) {
            let _ = std::fs::remove_file(dest);
            return Err(checksum_failure(expect.source));
        }
    }
    Ok(done.bytes)
}

fn checksum_failure(source: &str) -> ModError {
    ModError::new(
        "checksum_mismatch",
        502,
        format!("The download doesn't match the checksum in the {source}, so it was deleted."),
    )
}

fn download_failure(err: NetError, source: &str) -> ModError {
    match err {
        NetError::ChecksumMismatch { .. } => checksum_failure(source),
        NetError::TooLarge { .. } => ModError::new(
            "too_big",
            502,
            "The download is larger than it should be, so it was stopped.",
        ),
        NetError::BlockedScheme(_)
        | NetError::BlockedUrl(_)
        | NetError::BlockedHost(_)
        | NetError::BlockedAddress(_)
        | NetError::DnsFailed(_) => ModError::new("refused", 400, REFUSAL),
        NetError::HttpStatus(status) => ModError::new(
            "download_failed",
            502,
            format!("The download answered {status}."),
        ),
        _ => ModError::new("download_failed", 502, "The download couldn't finish."),
    }
}

/// The SHA-512 of a file's bytes as lower-case hex, read in chunks.
pub(crate) fn sha512_of(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}
