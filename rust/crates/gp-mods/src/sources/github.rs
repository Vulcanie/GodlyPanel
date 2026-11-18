//! GitHub releases. The release is read through the API (the token, when set, goes to that API only). The file to install is the
//! one release asset that fits the template, with its SHA-256 from the asset's digest or from a ".sha256" file beside it.
//! Nothing is downloaded here, except that small checksum file, which goes through the same guarded client.

use serde_json::Value;

use crate::context::Ctx;
use crate::error::ModError;
use crate::net::{api_client, api_json, download, download_client, Expect, Failure};
use crate::sources::{AssetInfo, BoxFuture, FileSpec, ModSource, Resolved, Side};
use crate::util::{encode_component, Scratch};

/// Files a release ships beside the mod that aren't the mod itself.
const NOT_THE_MOD: [&str; 3] = ["-sources.jar", "-javadoc.jar", "-dev.jar"];
/// The file types a mod ships as when the template names none.
const DEFAULT_ACCEPTS: [&str; 2] = [".jar", ".zip"];
const HOSTS: [&str; 4] = [
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
/// A checksum file is one line. Anything bigger is not one.
const CHECKSUM_MAX_BYTES: u64 = 4096;
const FAILED: Failure = Failure {
    code: "github_failed",
    label: "GitHub",
    auth: false,
};

pub struct GitHub;

/// A parsed reference: owner, repo, and the tag when one is pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Parsed {
    owner: String,
    repo: String,
    tag: Option<String>,
}

fn owner_ok(text: &str) -> bool {
    (1..=39).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn repo_ok(text: &str) -> bool {
    (1..=100).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && text != "."
        && text != ".."
}

fn tag_ok(text: &str) -> bool {
    (1..=100).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        && text != "."
        && text != ".."
}

fn bad_ref() -> ModError {
    ModError::bad("bad_ref", "That isn't a GitHub release.")
}

/// A reference is "owner/repo" or "owner/repo@tag". Each part is checked before anything is requested.
fn parse_ref(reference: &str) -> Result<Parsed, ModError> {
    let (repo_part, tag) = match reference.find('@') {
        Some(at) => (&reference[..at], Some(&reference[at + 1..])),
        None => (reference, None),
    };
    let parts: Vec<&str> = repo_part.split('/').collect();
    let [owner, repo] = parts.as_slice() else {
        return Err(bad_ref());
    };
    if !owner_ok(owner) || !repo_ok(repo) {
        return Err(bad_ref());
    }
    if let Some(t) = tag {
        if !tag_ok(t) {
            return Err(bad_ref());
        }
    }
    Ok(Parsed {
        owner: (*owner).to_owned(),
        repo: (*repo).to_owned(),
        tag: tag.map(str::to_owned),
    })
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// The release a reference names. The latest is taken only when no tag is pinned, and then never a draft or a prerelease.
async fn release_for(ctx: &Ctx, parsed: &Parsed) -> Result<Value, ModError> {
    let base = format!(
        "{}/repos/{}/{}/releases",
        ctx.endpoints.github, parsed.owner, parsed.repo
    );
    let (url, not_found) = match &parsed.tag {
        None => (
            format!("{base}/latest"),
            format!("GitHub has no release of {}/{}.", parsed.owner, parsed.repo),
        ),
        Some(tag) => (
            format!("{base}/tags/{}", encode_component(tag)),
            format!(
                "GitHub has no release of {}/{} tagged {tag}.",
                parsed.owner, parsed.repo
            ),
        ),
    };
    let token = ctx.gh_token().map(|t| format!("Bearer {t}"));
    let mut headers: Vec<(&str, &str)> = vec![("Accept", "application/vnd.github+json")];
    if let Some(value) = token.as_deref() {
        headers.push(("Authorization", value));
    }
    let client = api_client(ctx, &ctx.endpoints.github)?;
    let answer = api_json(&client, &url, &headers, &not_found, FAILED).await?;

    let well_formed = answer.is_object()
        && str_field(&answer, "tag_name").is_some_and(|t| !t.is_empty())
        && answer.get("assets").is_some_and(Value::is_array);
    if !well_formed {
        return Err(ModError::new(
            "github_failed",
            502,
            "GitHub sent a release this panel can't read.",
        ));
    }
    if parsed.tag.is_none()
        && (answer.get("draft").and_then(Value::as_bool) == Some(true)
            || answer.get("prerelease").and_then(Value::as_bool) == Some(true))
    {
        return Err(ModError::new(
            "no_matching_version",
            404,
            format!(
                "The latest release of {}/{} is a draft or prerelease. Pin its tag to install it.",
                parsed.owner, parsed.repo
            ),
        ));
    }
    Ok(answer)
}

/// The suffixes the template accepts. "archive" means .zip. Only a plain extension is kept, so an odd entry can't match everything.
fn suffixes_of(accepts: &[String]) -> Vec<String> {
    let list: Vec<String> = if accepts.is_empty() {
        DEFAULT_ACCEPTS.iter().map(|s| (*s).to_owned()).collect()
    } else {
        accepts.to_vec()
    };
    list.iter()
        .map(|a| {
            if a == "archive" {
                ".zip".to_owned()
            } else {
                a.clone()
            }
        })
        .filter(|a| {
            a.len() > 1
                && a.len() <= 11
                && a.starts_with('.')
                && a[1..]
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        .collect()
}

/// The release's assets that could be the mod: an accepted type, not a sources, javadoc or dev jar, with a usable address.
/// When a file is named in the context, only that file is kept.
fn matching_assets<'v>(release: &'v Value, ctx: &Ctx) -> Vec<&'v Value> {
    let suffixes = suffixes_of(&ctx.accepts);
    let assets = release
        .get("assets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    assets
        .iter()
        .filter(|a| {
            let Some(name) = str_field(a, "name").filter(|n| !n.is_empty()) else {
                return false;
            };
            if str_field(a, "browser_download_url").is_none() {
                return false;
            }
            let lower = name.to_ascii_lowercase();
            if NOT_THE_MOD.iter().any(|s| lower.ends_with(s)) {
                return false;
            }
            if !suffixes.iter().any(|s| lower.ends_with(s.as_str())) {
                return false;
            }
            match ctx.asset_name.as_deref().filter(|n| !n.is_empty()) {
                Some(wanted) => name == wanted,
                None => true,
            }
        })
        .collect()
}

fn size_of(asset: &Value) -> Option<u64> {
    asset
        .get("size")
        .and_then(Value::as_u64)
        .filter(|s| *s < (1u64 << 53))
}

/// The SHA-256 of an asset, from its digest, or from a ".sha256" file beside it. None when neither gives one that reads as one.
async fn checksum_of(
    ctx: &Ctx,
    asset: &Value,
    release: &Value,
) -> Result<Option<String>, ModError> {
    if let Some(digest) = str_field(asset, "digest") {
        if let Some(hex) = digest.strip_prefix("sha256:") {
            if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(Some(hex.to_ascii_lowercase()));
            }
        }
    }
    let Some(name) = str_field(asset, "name") else {
        return Ok(None);
    };
    let sibling_name = format!("{name}.sha256");
    let assets = release
        .get("assets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let Some(sibling) = assets
        .iter()
        .find(|a| str_field(a, "name") == Some(sibling_name.as_str()))
    else {
        return Ok(None);
    };
    let Some(url) = str_field(sibling, "browser_download_url") else {
        return Ok(None);
    };
    let size = sibling.get("size").and_then(Value::as_u64);
    if size.is_none_or(|s| s > CHECKSUM_MAX_BYTES) {
        return Ok(None);
    }

    // Read through the same guard as every download, so a redirect to another host is refused.
    let client = download_client(ctx, &HOSTS.map(str::to_owned));
    let work = Scratch::new("gp-sha-")?;
    let dest = work.path().join("checksum.sha256");
    let expect = Expect {
        sha256: None,
        sha1: None,
        sha512: None,
        size: None,
        max_bytes: CHECKSUM_MAX_BYTES,
        source: "GitHub release",
    };
    match download(&client, url, &dest, expect).await {
        Ok(_) => {}
        // A refused address is a refusal, as it is for any download. Any other failure just means there is no checksum.
        Err(err) if err.code() == "refused" => return Err(err),
        Err(_) => return Ok(None),
    }
    let text = std::fs::read(&dest)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let head = text
        .get(..64)
        .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    let boundary_ok = text
        .as_bytes()
        .get(64)
        .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
    Ok(head.filter(|_| boundary_ok).map(str::to_ascii_lowercase))
}

/// The one asset to install. Several that fit need the person to name one; none is an error.
fn choose_asset<'v>(release: &'v Value, ctx: &Ctx) -> Result<&'v Value, ModError> {
    let found = matching_assets(release, ctx);
    match found.as_slice() {
        [] => Err(ModError::new(
            "no_matching_asset",
            404,
            "This release has no file this game can use.",
        )),
        [only] => Ok(only),
        many => {
            let names: Vec<&str> = many
                .iter()
                .take(25)
                .filter_map(|a| str_field(a, "name"))
                .collect();
            Err(ModError::new(
                "choose_asset",
                409,
                "This release has several files that fit. Choose one.",
            )
            .with_details(serde_json::json!({ "assets": names })))
        }
    }
}

impl ModSource for GitHub {
    fn id(&self) -> &'static str {
        "github"
    }

    fn label(&self) -> &'static str {
        "GitHub releases"
    }

    fn hosts(&self, _reference: &str) -> Vec<String> {
        HOSTS.iter().map(|h| (*h).to_owned()).collect()
    }

    fn resolve<'a>(
        &'a self,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Resolved, ModError>> {
        Box::pin(async move {
            let parsed = parse_ref(reference)?;
            let release = release_for(ctx, &parsed).await?;
            let asset = choose_asset(&release, ctx)?;
            let sha256 = checksum_of(ctx, asset, &release).await?;

            let file = FileSpec {
                url: str_field(asset, "browser_download_url")
                    .unwrap_or("")
                    .to_owned(),
                name: str_field(asset, "name").unwrap_or("").to_owned(),
                size: size_of(asset),
                sha256,
                ..FileSpec::default()
            };
            let name = format!("{}/{}", parsed.owner, parsed.repo);
            Ok(Resolved {
                source: "github".to_owned(),
                reference: match &parsed.tag {
                    None => name.clone(),
                    Some(tag) => format!("{name}@{tag}"),
                },
                name,
                version: str_field(&release, "tag_name").unwrap_or("").to_owned(),
                side: Side::Both,
                files: vec![file],
                dependencies: Vec::new(),
            })
        })
    }

    fn assets<'a>(
        &'a self,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Vec<AssetInfo>, ModError>> {
        Box::pin(async move {
            let parsed = parse_ref(reference)?;
            let release = release_for(ctx, &parsed).await?;
            Ok(matching_assets(&release, ctx)
                .into_iter()
                .filter_map(|a| {
                    str_field(a, "name").map(|name| AssetInfo {
                        name: name.to_owned(),
                        size: size_of(a),
                    })
                })
                .collect())
        })
    }
}
