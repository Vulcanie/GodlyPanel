//! `detect_source`: works out which source a pasted address or name belongs to. It only reads text; it never fetches, so pasting
//! a link cannot reach the network by itself. Every rule and limit is the one in Node's `modSources/index.js`.

use crate::sources::thunderstore::parse_package_ref;
use crate::util::utf16_len;

/// Longer than this is not a mod address.
const MAX_INPUT: usize = 2048;
/// The file types a mod ships as when an address names one directly.
const DIRECT_EXTENSIONS: [&str; 5] = [".zip", ".jar", ".dll", ".pak", ".vpk"];
/// Host suffixes that name this machine or its network.
const LOCAL_SUFFIXES: [&str; 3] = [".localhost", ".local", ".internal"];

/// The source and reference a text names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub source: &'static str,
    pub reference: String,
}

/// Input is trimmed first. Returns None for anything that isn't a mod address. Never fails.
pub fn detect_source(input: &str) -> Option<Detected> {
    let text = input.trim();
    if text.is_empty() || utf16_len(text) > MAX_INPUT {
        return None;
    }
    // Control characters would survive into the reference but not the URL parser's view of it, so a URL could hide one.
    if text.chars().any(|c| c.is_ascii_control()) {
        return None;
    }

    // A bare number is a Steam Workshop item id.
    if is_workshop_id(text) {
        return Some(Detected {
            source: "workshop",
            reference: text.to_owned(),
        });
    }

    if let Some(url) = parse_https(text) {
        return from_url(&url, text);
    }

    // Not an https address. A URL-shaped string is never a package name, so stop here.
    if text.contains('/') {
        return None;
    }

    // Owner-Name or Owner-Name-1.2.3.
    let package = parse_package_ref(text).ok()?;
    let reference = match package.version {
        Some(version) => format!("{}-{}-{version}", package.owner, package.name),
        None => format!("{}-{}", package.owner, package.name),
    };
    Some(Detected {
        source: "thunderstore",
        reference,
    })
}

/// Three to twelve ASCII digits.
pub(crate) fn is_workshop_id(text: &str) -> bool {
    (3..=12).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

/// Parses an address that is https, carries no user name or password, and uses the default port. Anything else is None.
fn parse_https(text: &str) -> Option<url::Url> {
    let url = url::Url::parse(text).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if url.port().is_some() {
        return None;
    }
    Some(url)
}

/// The rules for each host. A rule matches the parsed host exactly, so a host that merely contains a name can't match.
fn from_url(url: &url::Url, text: &str) -> Option<Detected> {
    let host = url.host_str().unwrap_or("");
    let path = url.path();

    if (host == "steamcommunity.com" || host == "www.steamcommunity.com")
        && matches!(
            path,
            "/sharedfiles/filedetails"
                | "/sharedfiles/filedetails/"
                | "/workshop/filedetails"
                | "/workshop/filedetails/"
        )
    {
        let id = url
            .query_pairs()
            .find(|(k, _)| k == "id")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        return is_workshop_id(&id).then_some(Detected {
            source: "workshop",
            reference: id,
        });
    }

    if host == "thunderstore.io" {
        return thunderstore_path(path).map(|(owner, name)| Detected {
            source: "thunderstore",
            reference: format!("{owner}-{name}"),
        });
    }

    if host == "modrinth.com" {
        return modrinth_path(path).map(|slug| Detected {
            source: "modrinth",
            reference: slug,
        });
    }

    if host == "curseforge.com" || host == "www.curseforge.com" {
        return curseforge_path(path).map(|slug| Detected {
            source: "curseforge",
            reference: slug,
        });
    }

    if host == "github.com" {
        if let Some((repo, tag)) = github_path(path) {
            let reference = match tag {
                Some(tag) => format!("{repo}@{tag}"),
                None => repo,
            };
            return Some(Detected {
                source: "github",
                reference,
            });
        }
        // A pasted release asset (.../releases/download/v1/x.jar) is a direct file, so it falls through to the rule below.
    }

    // Any other https address is a direct file, but only when the path names a file type a mod ships as.
    let lower = path.to_ascii_lowercase();
    if DIRECT_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) && !unsafe_host(host) {
        return Some(Detected {
            source: "url",
            reference: text.to_owned(),
        });
    }
    None
}

/// A short token of allowed characters: 1 to `max` long.
fn token_ok(text: &str, max: usize, allowed: impl Fn(u8) -> bool) -> bool {
    (1..=max).contains(&text.len()) && text.bytes().all(allowed)
}

/// `/c/{community}/p/{owner}/{name}` with anything after. Returns (owner, name).
fn thunderstore_path(path: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = path.strip_prefix('/')?.splitn(6, '/').collect();
    if parts.len() < 5 || parts[0] != "c" || parts[2] != "p" {
        return None;
    }
    let community_ok = token_ok(parts[1], 64, |b| {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    });
    let word = |s: &str| token_ok(s, usize::MAX, |b| b.is_ascii_alphanumeric() || b == b'_');
    (community_ok && word(parts[3]) && word(parts[4]))
        .then(|| (parts[3].to_owned(), parts[4].to_owned()))
}

/// `/{mod type}/{slug}` with anything after. Returns the slug.
fn modrinth_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.strip_prefix('/')?.splitn(3, '/').collect();
    let kinds = [
        "mod",
        "plugin",
        "datapack",
        "resourcepack",
        "modpack",
        "shader",
    ];
    if parts.len() < 2 || !kinds.contains(&parts[0]) {
        return None;
    }
    token_ok(parts[1], 64, |b| {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    })
    .then(|| parts[1].to_owned())
}

/// `/{game}/{class}/{slug}` with anything after, lower-case only. Returns the slug.
fn curseforge_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.strip_prefix('/')?.splitn(4, '/').collect();
    if parts.len() < 3 {
        return None;
    }
    let lower = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (token_ok(parts[0], 64, lower)
        && token_ok(parts[1], 64, lower)
        && token_ok(parts[2], 64, lower))
    .then(|| parts[2].to_owned())
}

/// `/{owner}/{repo}` with an optional `/releases`, `/releases/latest` or `/releases/tag/{tag}` and an optional trailing slash.
/// Returns the "owner/repo" text and the tag, when one is named.
fn github_path(path: &str) -> Option<(String, Option<String>)> {
    let mut parts = path.strip_prefix('/')?.splitn(3, '/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    let owner_ok = token_ok(owner, 39, |b| b.is_ascii_alphanumeric() || b == b'-');
    let repo_ok = token_ok(repo, 100, |b| {
        b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-'
    });
    if !owner_ok || !repo_ok {
        return None;
    }
    let tag_ok = |t: &str| {
        token_ok(t, 100, |b| {
            b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-'
        })
    };
    let tag = match parts.next() {
        None
        | Some("")
        | Some("releases")
        | Some("releases/")
        | Some("releases/latest")
        | Some("releases/latest/") => None,
        Some(rest) => {
            let tagged = rest
                .strip_prefix("releases/tag/")
                .map(|t| t.strip_suffix('/').unwrap_or(t));
            match tagged {
                Some(t) if tag_ok(t) => Some(t.to_owned()),
                _ => return None,
            }
        }
    };
    Some((format!("{owner}/{repo}"), tag))
}

/// A host the panel will not download from: this machine, its network, or a raw IP address.
fn unsafe_host(hostname: &str) -> bool {
    let host = hostname.strip_suffix('.').unwrap_or(hostname);
    if host == "localhost" || LOCAL_SUFFIXES.iter().any(|s| host.ends_with(s)) {
        return true;
    }
    if host.starts_with('[') {
        return true; // an IPv6 literal, like [::1]
    }
    is_ipv4_literal(host)
}

/// Four groups of one to three digits separated by dots.
fn is_ipv4_literal(host: &str) -> bool {
    let groups: Vec<&str> = host.split('.').collect();
    groups.len() == 4
        && groups
            .iter()
            .all(|g| (1..=3).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_digit()))
}
