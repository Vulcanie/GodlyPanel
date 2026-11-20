//! Reading a GitHub release for the updater: versions, the checksum in the notes, the names the updater will download, the
//! hosts it trusts, and the release's `update-manifest.json` (`src/server/util/releaseVersions.js`, the release parts of
//! `services/panelUpdate.js`). Nothing here does I/O; the callers fetch the text and pass it in.

use std::cmp::Ordering;

use serde_json::{json, Map, Value};

/// The release asset that holds the manifest (Node's `MANIFEST_ASSET`).
pub const MANIFEST_ASSET: &str = gp_update::manifest::MANIFEST_ASSET;
/// The release asset that holds the manifest's signature.
pub const SIGNATURE_ASSET: &str = gp_update::manifest::SIGNATURE_ASSET;
/// The hosts a download may come from, and their sub-domains (Node's `TRUSTED_HOSTS`).
pub const TRUSTED_HOSTS: [&str; 4] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// Largest integer JavaScript holds exactly (`Number.isSafeInteger`).
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// The release's downloads for the updater: the whole package or the app-only zip.
pub fn is_payload_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("GodlyPanel-") else {
        return false;
    };
    let Some(middle) = rest
        .strip_suffix("-win.zip")
        .or_else(|| rest.strip_suffix("-app.zip"))
    else {
        return false;
    };
    !middle.is_empty()
        && middle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// The asset the release list shows as "the download" (`^GodlyPanel-.+-win\.zip$`).
pub fn is_windows_zip(name: &str) -> bool {
    name.strip_prefix("GodlyPanel-")
        .and_then(|rest| rest.strip_suffix("-win.zip"))
        .is_some_and(|middle| !middle.is_empty())
}

/// Semver order with pre-releases: `0.1.0-alpha.2 < 0.1.0-alpha.10 < 0.1.0`. A version that does not parse compares equal.
pub fn compare_versions(a: &str, b: &str) -> i32 {
    let (Some((x_core, x_pre)), Some((y_core, y_pre))) = (parse_version(a), parse_version(b))
    else {
        return 0;
    };
    for (p, q) in x_core.iter().zip(y_core.iter()) {
        if p != q {
            return if p < q { -1 } else { 1 };
        }
    }
    match (x_pre, y_pre) {
        (None, None) => 0,
        (None, Some(_)) => 1,
        (Some(_), None) => -1,
        (Some(x), Some(y)) => compare_pre(&x, &y),
    }
}

type Parsed = ([u64; 3], Option<Vec<String>>);

fn parse_version(text: &str) -> Option<Parsed> {
    let trimmed = text.trim();
    let mut rest = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let mut core = [0u64; 3];
    for (i, slot) in core.iter_mut().enumerate() {
        if i > 0 {
            rest = rest.strip_prefix('.')?;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        *slot = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
    }
    let pre = rest.strip_prefix('-').and_then(|after| {
        let n = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-')
            .count();
        (n > 0).then(|| after[..n].split('.').map(str::to_owned).collect())
    });
    Some((core, pre))
}

fn compare_pre(x: &[String], y: &[String]) -> i32 {
    for i in 0..x.len().max(y.len()) {
        let (p, q) = match (x.get(i), y.get(i)) {
            (None, _) => return -1,
            (_, None) => return 1,
            (Some(p), Some(q)) => (p, q),
        };
        let (pn, qn) = (is_digits(p), is_digits(q));
        if pn && qn {
            match compare_numbers(p, q) {
                Ordering::Less => return -1,
                Ordering::Greater => return 1,
                Ordering::Equal => {}
            }
        } else if pn != qn {
            return if pn { -1 } else { 1 };
        } else if p != q {
            return if p < q { -1 } else { 1 };
        }
    }
    0
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Numeric order of two digit strings of any length.
fn compare_numbers(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The SHA-256 the release notes give for an asset, in lower case. Node's rule: the first 64-hex word (word boundaries on
/// both sides) that starts within 200 characters after an occurrence of the file name.
pub fn checksum_from_notes(notes: &str, asset_name: &str) -> Option<String> {
    if notes.is_empty() || asset_name.is_empty() {
        return None;
    }
    let bytes = notes.as_bytes();
    let mut from = 0;
    while let Some(found) = notes[from..].find(asset_name) {
        let end = from + found + asset_name.len();
        for skip in 0..=200usize {
            let at = end + skip;
            if at + 64 > bytes.len() {
                break;
            }
            let hex = &bytes[at..at + 64];
            let starts = at == 0 || !is_word(bytes[at - 1]);
            let ends = at + 64 == bytes.len() || !is_word(bytes[at + 64]);
            if starts && ends && hex.iter().all(u8::is_ascii_hexdigit) {
                return std::str::from_utf8(hex).ok().map(str::to_ascii_lowercase);
            }
        }
        from = end;
    }
    None
}

/// The SHA-256 format the manifest and the notes use: 64 lower-case hex characters.
pub fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a download address may be fetched: https, and a host that is one of the trusted ones or ends in ".<one>".
/// Node's `trusted()`. A test that points the updater at its own server (`GHP_UPDATE_API`) trusts every address.
pub fn trusted_url(url: &str, overridden: bool) -> bool {
    if overridden {
        return true;
    }
    let Some(rest) = strip_prefix_ci(url, "https://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.starts_with('[') {
        return false;
    }
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    !host.is_empty()
        && TRUSTED_HOSTS
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// `describeRelease`: a GitHub release as the panel shows it. Keys in Node's order.
pub fn describe_release(release: &Value) -> Value {
    let tag = js_text(release.get("tag_name"));
    let version = tag.strip_prefix('v').unwrap_or(&tag).to_owned();
    let name = match release.get("name") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => tag.clone(),
    };
    let body = release.get("body").and_then(Value::as_str).unwrap_or("");
    let assets: Vec<Value> = release
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let window = assets
        .iter()
        .find(|a| asset_name(a).is_some_and(is_windows_zip));
    let asset = match window {
        Some(a) => {
            let name = asset_name(a).unwrap_or("").to_owned();
            json!({
                "name": name,
                "size": a.get("size").cloned().unwrap_or(Value::Null),
                "url": a.get("browser_download_url").cloned().unwrap_or(Value::Null),
                "sha256": checksum_from_notes(body, &name),
            })
        }
        None => Value::Null,
    };
    let listed: Vec<Value> = assets
        .iter()
        .filter(|a| {
            asset_name(a)
                .is_some_and(|n| is_payload_name(n) || n == MANIFEST_ASSET || n == SIGNATURE_ASSET)
        })
        .map(|a| {
            json!({
                "name": asset_name(a).unwrap_or(""),
                "size": a.get("size").cloned().unwrap_or(Value::Null),
                "url": a.get("browser_download_url").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    json!({
        "version": version,
        "name": name,
        "prerelease": truthy(release.get("prerelease")),
        "publishedAt": release.get("published_at").cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null),
        "notes": body,
        "pageUrl": release.get("html_url").cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null),
        "asset": asset,
        "assets": listed,
        "manifest": Value::Null,
        "signature": "not-checked",
    })
}

fn asset_name(asset: &Value) -> Option<&str> {
    asset.get("name").and_then(Value::as_str)
}

/// `String(value)` for a value from a release: a string as it is, a missing one as "undefined".
fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => "[object Object]".into(),
    }
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

/// One download named by the manifest, checked against the release's own assets (`payloadOf`).
fn payload_of(entry: Option<&Value>, assets: &[Value]) -> Value {
    let Some(p) = entry.filter(|v| v.is_object()) else {
        return Value::Null;
    };
    let name = js_text(p.get("name"));
    let sha = js_text(p.get("sha256"));
    let size = p.get("size").and_then(Value::as_f64);
    let size_ok = size.is_some_and(|n| n.fract() == 0.0 && n > 0.0 && n <= MAX_SAFE);
    if !is_payload_name(&name) || !is_sha256(&sha) || !size_ok {
        return Value::Null;
    }
    let Some(asset) = assets.iter().find(|a| asset_name(a) == Some(name.as_str())) else {
        return Value::Null;
    };
    json!({
        "name": name,
        "size": size.map(|n| n as u64).unwrap_or(0),
        "sha256": sha,
        "url": asset.get("url").cloned().unwrap_or(Value::Null),
    })
}

/// `readManifest`: the release's manifest text, checked. It has to be for this very release, and may only name downloads that
/// are attached to it. Null when it is not usable.
pub fn read_manifest(release: &Value, text: &str) -> Value {
    let Ok(manifest) = serde_json::from_str::<Value>(text) else {
        return Value::Null;
    };
    let format_ok = manifest.get("format").and_then(Value::as_f64) == Some(1.0);
    let version = manifest.get("version").and_then(Value::as_str);
    let electron = manifest.get("electron").and_then(Value::as_str);
    let release_version = release.get("version").and_then(Value::as_str);
    let (Some(version), Some(electron), true) = (version, electron, format_ok) else {
        return Value::Null;
    };
    if Some(version) != release_version {
        return Value::Null;
    }
    let assets: Vec<Value> = release
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let full = payload_of(manifest.get("full"), &assets);
    let app = payload_of(manifest.get("app"), &assets);
    if full.is_null() && app.is_null() {
        return Value::Null;
    }
    let mut out = Map::new();
    out.insert("version".into(), json!(version));
    out.insert("electron".into(), json!(electron));
    out.insert("full".into(), full);
    out.insert("app".into(), app);
    Value::Object(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn versions_order_the_way_semver_does() {
        let order = [
            "0.1.0-alpha.2",
            "0.1.0-alpha.10",
            "0.1.0-beta.1",
            "0.1.0",
            "0.1.1",
            "0.2.0",
            "1.0.0",
        ];
        for (i, a) in order.iter().enumerate() {
            for (j, b) in order.iter().enumerate() {
                let want = (i as i32 - j as i32).signum();
                assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
            }
        }
        assert_eq!(compare_versions("v0.1.0", "0.1.0"), 0);
        assert_eq!(compare_versions("junk", "0.1.0"), 0);
    }

    #[test]
    fn the_notes_checksum_is_found_near_the_file_name() {
        let notes = format!(
            "### Verify\n\nSHA-256 of `GodlyPanel-0.2.0-win.zip`:\n\n```\n{}\n```\n",
            "A".repeat(64)
        );
        assert_eq!(
            checksum_from_notes(&notes, "GodlyPanel-0.2.0-win.zip"),
            Some("a".repeat(64))
        );
        assert_eq!(checksum_from_notes(&notes, "Other.zip"), None);
        assert_eq!(checksum_from_notes("", "x.zip"), None);
    }

    #[test]
    fn a_hex_run_longer_than_64_is_not_a_checksum() {
        let notes = format!("GodlyPanel-1-win.zip {}", "a".repeat(65));
        assert_eq!(checksum_from_notes(&notes, "GodlyPanel-1-win.zip"), None);
    }

    #[test]
    fn the_checksum_must_start_within_200_characters() {
        let far = format!("x.zip{}{}", " ".repeat(201), "b".repeat(64));
        assert_eq!(checksum_from_notes(&far, "x.zip"), None);
        let near = format!("x.zip{}{}", " ".repeat(200), "b".repeat(64));
        assert_eq!(checksum_from_notes(&near, "x.zip"), Some("b".repeat(64)));
    }

    #[test]
    fn only_the_named_downloads_are_accepted() {
        assert!(is_payload_name("GodlyPanel-0.1.0-alpha.3-win.zip"));
        assert!(is_payload_name("GodlyPanel-1.0.0-app.zip"));
        assert!(!is_payload_name("GodlyPanel-win.zip"));
        assert!(!is_payload_name("GodlyPanel-1.0.0-linux.zip"));
        assert!(!is_payload_name("GodlyPanel-1.0 evil-win.zip"));
        assert!(is_windows_zip("GodlyPanel-1.0.0-win.zip"));
        assert!(!is_windows_zip("GodlyPanel--win.zip"));
    }

    #[test]
    fn trusted_addresses_are_https_on_github_hosts_only() {
        assert!(trusted_url("https://github.com/a/b.zip", false));
        assert!(trusted_url(
            "https://objects.githubusercontent.com/x",
            false
        ));
        assert!(trusted_url("HTTPS://GitHub.com/x", false));
        assert!(trusted_url("https://user@github.com:443/x", false));
        assert!(!trusted_url("http://github.com/x", false), "plain http");
        assert!(!trusted_url("https://evil.example.com/x", false));
        assert!(!trusted_url("https://notgithub.com/x", false));
        assert!(!trusted_url("https://github.com.evil.example/x", false));
        assert!(!trusted_url(
            "https://evilobjects.githubusercontent.com.example/x",
            false
        ));
        assert!(
            trusted_url("http://127.0.0.1:9/x", true),
            "the test override trusts all"
        );
    }

    #[test]
    fn a_release_is_described_with_the_checksum_from_its_notes() {
        let sha = "c".repeat(64);
        let release = json!({
            "tag_name": "v0.1.0-alpha.3",
            "name": "",
            "prerelease": true,
            "published_at": "2026-10-01T00:00:00Z",
            "html_url": "https://x/rel",
            "body": format!("SHA-256 of GodlyPanel-0.1.0-alpha.3-win.zip:\n{sha}"),
            "assets": [
                {"name": "GodlyPanel-0.1.0-alpha.3-win.zip", "size": 10, "browser_download_url": "https://github.com/d.zip"},
                {"name": "readme.txt", "size": 1, "browser_download_url": "https://github.com/r"}
            ]
        });
        let d = describe_release(&release);
        assert_eq!(d["version"], "0.1.0-alpha.3");
        assert_eq!(
            d["name"], "v0.1.0-alpha.3",
            "an empty name falls back to the tag"
        );
        assert_eq!(d["asset"]["sha256"], sha);
        assert_eq!(
            d["assets"].as_array().map(Vec::len),
            Some(1),
            "only the updater's names are listed"
        );
        assert_eq!(d["signature"], "not-checked");
        let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "version",
                "name",
                "prerelease",
                "publishedAt",
                "notes",
                "pageUrl",
                "asset",
                "assets",
                "manifest",
                "signature"
            ]
        );
    }

    fn release_with(version: &str) -> Value {
        json!({
            "version": version,
            "assets": [
                {"name": "GodlyPanel-1.2.3-win.zip", "size": 20, "url": "https://github.com/full.zip"},
                {"name": "GodlyPanel-1.2.3-app.zip", "size": 10, "url": "https://github.com/app.zip"}
            ]
        })
    }

    #[test]
    fn a_manifest_names_downloads_that_are_attached_to_the_release() {
        let sha = "d".repeat(64);
        let text = json!({
            "format": 1, "version": "1.2.3", "electron": "44.4.5",
            "full": {"name": "GodlyPanel-1.2.3-win.zip", "size": 20, "sha256": sha},
            "app": {"name": "GodlyPanel-9.9.9-app.zip", "size": 10, "sha256": sha}
        })
        .to_string();
        let m = read_manifest(&release_with("1.2.3"), &text);
        assert_eq!(m["full"]["url"], "https://github.com/full.zip");
        assert!(m["app"].is_null(), "a name that is not attached is dropped");
        assert_eq!(m["electron"], "44.4.5");
    }

    #[test]
    fn a_manifest_for_another_release_or_format_is_ignored() {
        let sha = "d".repeat(64);
        let full = json!({"name": "GodlyPanel-1.2.3-win.zip", "size": 20, "sha256": sha});
        let other =
            json!({"format": 1, "version": "9.9.9", "electron": "1", "full": full}).to_string();
        assert!(read_manifest(&release_with("1.2.3"), &other).is_null());
        let format =
            json!({"format": 2, "version": "1.2.3", "electron": "1", "full": full}).to_string();
        assert!(read_manifest(&release_with("1.2.3"), &format).is_null());
        assert!(read_manifest(&release_with("1.2.3"), "not json").is_null());
        let bad_sha = json!({"format": 1, "version": "1.2.3", "electron": "1", "full": {"name": "GodlyPanel-1.2.3-win.zip", "size": 20, "sha256": "xyz"}}).to_string();
        assert!(read_manifest(&release_with("1.2.3"), &bad_sha).is_null());
    }
}
