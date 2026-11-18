//! Thunderstore packages. A reference is `Owner-Name` or `Owner-Name-1.2.3`. `resolve` reads the package's metadata. `install`
//! (Valheim) puts BepInEx in first when it is missing, then each package and its dependencies, unpacked into the plugins folder.
//! Every download goes through the guarded client with Thunderstore's own host as the allow-list, so the redirect and address
//! checks are the same as for any other download. The Node switch that turned that check off is not ported.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::context::Ctx;
use crate::error::ModError;
use crate::net::{api_client, api_json, download, download_client, Expect, Failure};
use crate::placement::unpack;
use crate::sources::{BoxFuture, DepRef, FileSpec, Installed, ModSource, Resolved, Side};
use crate::templates::{Adapter, ServerTarget};
use crate::util::{copy_tree, io_failure, move_tree, present, Scratch};

/// The longest a mod package may nest its dependencies.
const MAX_DEPTH: u32 = 6;
/// Thunderstore's own host, which is also the allow-list for its downloads.
const HOST: &str = "thunderstore.io";
/// Thunderstore's largest download: 500 MB.
const MAX_PACKAGE_BYTES: u64 = 500 * 1024 * 1024;
/// Files a framework pack carries that are not part of the game folder.
const FRAMEWORK_SKIP: [&str; 4] = ["manifest.json", "icon.png", "readme.md", "changelog.md"];

/// One package in the recursion: the set of packages seen so far, and the names installed for it.
type PackageOutcome = Result<(HashSet<String>, Vec<String>), ModError>;

const FAILED: Failure = Failure {
    code: "thunderstore_failed",
    label: "Thunderstore",
    auth: false,
};

/// A parsed package name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRef {
    pub owner: String,
    pub name: String,
    pub version: Option<String>,
}

const PACKAGE_HINT: &str = "Use a package name like \"Owner-Name\" (optionally \"-1.2.3\"), or its Thunderstore page address.";
const PACKAGE_HINT_PLAIN: &str = "Use a package name like \"Owner-Name\" (optionally \"-1.2.3\").";

fn is_word(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Reads `Owner-Name` or `Owner-Name-1.2.3`, trimmed. Anything else is a bad package.
pub(crate) fn parse_package_ref(text: &str) -> Result<PackageRef, ModError> {
    let trimmed = text.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    let refused = || ModError::bad("bad_package", PACKAGE_HINT);
    match parts.as_slice() {
        [owner, name] if is_word(owner) && is_word(name) => Ok(PackageRef {
            owner: (*owner).to_owned(),
            name: (*name).to_owned(),
            version: None,
        }),
        [owner, name, version] if is_word(owner) && is_word(name) && is_version(version) => {
            Ok(PackageRef {
                owner: (*owner).to_owned(),
                name: (*name).to_owned(),
                version: Some((*version).to_owned()),
            })
        }
        _ => Err(refused()),
    }
}

/// A resolve reference: a package name, never a page address.
fn parse_resolve_ref(text: &str) -> Result<PackageRef, ModError> {
    if text.contains('/') {
        return Err(ModError::bad("bad_package", PACKAGE_HINT_PLAIN));
    }
    parse_package_ref(text)
}

/// The text a package reference is stored under.
fn package_ref_text(package: &PackageRef) -> String {
    match &package.version {
        Some(version) => format!("{}-{}-{version}", package.owner, package.name),
        None => format!("{}-{}", package.owner, package.name),
    }
}

/// The package name the way Thunderstore writes it, when the answer's full name is in that form.
fn full_name_ok(text: &str) -> bool {
    match text.split_once('-') {
        Some((owner, name)) => is_word(owner) && is_word(name) && !name.contains('-'),
        None => false,
    }
}

pub struct Thunderstore;

impl ModSource for Thunderstore {
    fn id(&self) -> &'static str {
        "thunderstore"
    }

    fn label(&self) -> &'static str {
        "Thunderstore"
    }

    fn hosts(&self, _reference: &str) -> Vec<String> {
        vec![HOST.to_owned()]
    }

    fn resolve<'a>(
        &'a self,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Resolved, ModError>> {
        Box::pin(async move {
            let parsed = parse_resolve_ref(reference)?;
            let client = api_client(ctx, &ctx.endpoints.thunderstore)?;
            let pkg = fetch_package(&client, ctx, &parsed.owner, &parsed.name).await?;

            let entry = pick_version(&pkg, parsed.version.as_deref());
            let number = entry
                .and_then(|e| e.get("version_number"))
                .and_then(Value::as_str);
            let download_url = entry
                .and_then(|e| e.get("download_url"))
                .and_then(Value::as_str);
            let (Some(number), Some(download_url)) = (number, download_url) else {
                return Err(ModError::new(
                    "not_found",
                    404,
                    format!(
                        "Thunderstore has no version {} of {}-{}.",
                        parsed.version.as_deref().unwrap_or("to install"),
                        parsed.owner,
                        parsed.name
                    ),
                ));
            };

            let pkg_name = match pkg.get("full_name").and_then(Value::as_str) {
                Some(full) if full_name_ok(full) => full.to_owned(),
                _ => format!("{}-{}", parsed.owner, parsed.name),
            };
            let mut dependencies = Vec::new();
            for dep in list_of(entry, "dependencies") {
                let text = dep
                    .as_str()
                    .ok_or_else(|| ModError::bad("bad_package", PACKAGE_HINT_PLAIN))?;
                let package = parse_resolve_ref(text)?;
                dependencies.push(DepRef {
                    source: "thunderstore".to_owned(),
                    reference: package_ref_text(&package),
                });
            }

            Ok(Resolved {
                source: "thunderstore".to_owned(),
                reference: package_ref_text(&parsed),
                name: pkg_name.clone(),
                version: number.to_owned(),
                side: Side::Both,
                files: vec![FileSpec {
                    url: download_url.to_owned(),
                    name: format!("{pkg_name}.zip"),
                    ..FileSpec::default()
                }],
                dependencies,
            })
        })
    }

    fn installs_itself(&self) -> bool {
        true
    }

    fn install<'a>(
        &'a self,
        target: &'a ServerTarget,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Installed, ModError>> {
        Box::pin(async move { install_mod(target, reference, ctx).await })
    }
}

/// The list at `key` of an object, or nothing when it is missing or not a list.
fn list_of<'v>(value: Option<&'v Value>, key: &str) -> Vec<&'v Value> {
    value
        .and_then(|v| v.get(key))
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default()
}

/// The answer's `latest` version, or the one a pinned version names. A pinned version must be one the package has.
fn pick_version<'v>(pkg: &'v Value, version: Option<&str>) -> Option<&'v Value> {
    let latest = pkg.get("latest").filter(|v| v.is_object());
    match version {
        None => latest,
        Some(wanted) => {
            let matches =
                |v: &&Value| v.get("version_number").and_then(Value::as_str) == Some(wanted);
            match pkg.get("versions").and_then(Value::as_array) {
                Some(versions) => versions.iter().find(matches),
                None => latest.filter(matches),
            }
        }
    }
}

/// One package's metadata from the API.
async fn fetch_package(
    client: &gp_net::Client,
    ctx: &Ctx,
    owner: &str,
    name: &str,
) -> Result<Value, ModError> {
    let url = format!(
        "{}/api/experimental/package/{owner}/{name}/",
        ctx.endpoints.thunderstore
    );
    let not_found = format!("Thunderstore has no package {owner}-{name}.");
    api_json(client, &url, &[], &not_found, FAILED).await
}

/// Installs a Thunderstore reference into the target: the framework first when it is missing, then the package and its dependencies.
async fn install_mod(
    target: &ServerTarget,
    reference: &str,
    ctx: &Ctx,
) -> Result<Installed, ModError> {
    if target.template.adapter != Adapter::Thunderstore {
        return Err(ModError::bad(
            "unsupported",
            "This game doesn't take Thunderstore mods.",
        ));
    }
    let parsed = parse_package_ref(reference)?;
    let api = api_client(ctx, &ctx.endpoints.thunderstore)?;
    let downloads = download_client(ctx, &[HOST.to_owned()]);

    let mut installed = Vec::new();
    if let Some(framework) = target.template.framework {
        if !framework_installed(&target.root) {
            installed.push(
                install_framework(
                    target,
                    &api,
                    &downloads,
                    ctx,
                    framework.owner,
                    framework.name,
                )
                .await?,
            );
        }
    }
    fs::create_dir_all(&target.mods_dir).map_err(io_failure)?;
    let (_, names) = install_package(
        PackageCall {
            api: &api,
            downloads: &downloads,
            ctx,
            target,
        },
        parsed.owner,
        parsed.name,
        parsed.version,
        HashSet::new(),
        0,
    )
    .await?;
    installed.extend(names);
    Ok(Installed { installed })
}

/// BepInEx is in place when its core folder or its loader DLL is there.
fn framework_installed(root: &Path) -> bool {
    present(&root.join("BepInEx").join("core")) || present(&root.join("winhttp.dll"))
}

/// Downloads a framework pack and copies its game files next to the server; its manifest, icon and readme are left out.
async fn install_framework(
    target: &ServerTarget,
    api: &gp_net::Client,
    downloads: &gp_net::Client,
    ctx: &Ctx,
    owner: &str,
    name: &str,
) -> Result<String, ModError> {
    let pkg = fetch_package(api, ctx, owner, name).await?;
    let latest = pkg.get("latest").filter(|v| v.is_object()).ok_or_else(|| {
        ModError::new(
            "not_found",
            404,
            format!("Thunderstore has no version to install of {owner}-{name}."),
        )
    })?;
    let number = latest
        .get("version_number")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let url = download_url_of(latest)?;

    let work = Scratch::new("gp-bepinex-")?;
    let zip = work.path().join("pack.zip");
    download_package(downloads, url, &zip).await?;
    let scratch = unpack(&zip)?;

    let top: Vec<_> = fs::read_dir(scratch.path())
        .map_err(io_failure)?
        .flatten()
        .collect();
    let inner = match top.as_slice() {
        [only] if only.file_type().is_ok_and(|t| t.is_dir()) => only.path(),
        _ => scratch.path().to_path_buf(),
    };
    fs::create_dir_all(&target.root).map_err(io_failure)?;
    for entry in fs::read_dir(&inner).map_err(io_failure)?.flatten() {
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        if FRAMEWORK_SKIP.contains(&entry_name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let from = entry.path();
        let to = target.root.join(&entry_name);
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(io_failure)?;
        }
    }
    Ok(format!("{owner}-{name} {number}"))
}

fn download_url_of(version: &Value) -> Result<&str, ModError> {
    version
        .get("download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ModError::new(
                "thunderstore_failed",
                502,
                "Thunderstore sent a version with no download address.",
            )
        })
}

/// A package's archive, through the guarded client, capped at Thunderstore's own limit.
async fn download_package(client: &gp_net::Client, url: &str, dest: &Path) -> Result<(), ModError> {
    let expect = Expect {
        sha256: None,
        sha1: None,
        sha512: None,
        size: None,
        max_bytes: MAX_PACKAGE_BYTES,
        source: "Thunderstore listing",
    };
    download(client, url, dest, expect).await.map(|_| ())
}

/// The clients and settings one run of the package recursion uses.
struct PackageCall<'a> {
    api: &'a gp_net::Client,
    downloads: &'a gp_net::Client,
    ctx: &'a Ctx,
    target: &'a ServerTarget,
}

/// Installs one package, its dependencies first. `seen` holds the packages already visited (lower-case), so a cycle ends.
/// The set is passed by value and returned, which keeps the recursion free of shared borrows.
fn install_package<'a>(
    call: PackageCall<'a>,
    owner: String,
    name: String,
    version: Option<String>,
    mut seen: HashSet<String>,
    depth: u32,
) -> BoxFuture<'a, PackageOutcome> {
    Box::pin(async move {
        let key = format!("{owner}-{name}").to_ascii_lowercase();
        if seen.contains(&key) || depth > MAX_DEPTH {
            return Ok((seen, Vec::new()));
        }
        seen.insert(key);
        let framework = call.target.template.framework;
        if let Some(fw) = framework {
            if owner.eq_ignore_ascii_case(fw.owner) && name.eq_ignore_ascii_case(fw.name) {
                return Ok((seen, Vec::new()));
            }
        }
        if owner.eq_ignore_ascii_case("bepinex") && name.to_ascii_lowercase().starts_with("bepinex")
        {
            return Ok((seen, Vec::new()));
        }

        let pkg = fetch_package(call.api, call.ctx, &owner, &name).await?;
        let chosen = pick_version(&pkg, version.as_deref()).ok_or_else(|| {
            ModError::new(
                "not_found",
                404,
                format!(
                    "{owner}-{name} has no version {}.",
                    version.as_deref().unwrap_or("to install")
                ),
            )
        })?;

        let mut installed = Vec::new();
        for dep in list_of(Some(chosen), "dependencies") {
            let Some(text) = dep.as_str() else {
                continue;
            };
            if let Ok(parsed) = parse_package_ref(text) {
                let (next_seen, names) = install_package(
                    PackageCall {
                        api: call.api,
                        downloads: call.downloads,
                        ctx: call.ctx,
                        target: call.target,
                    },
                    parsed.owner,
                    parsed.name,
                    parsed.version,
                    seen,
                    depth + 1,
                )
                .await?;
                seen = next_seen;
                installed.extend(names);
            }
        }

        let number = chosen
            .get("version_number")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let url = download_url_of(chosen)?;
        let work = Scratch::new("gp-ts-")?;
        let zip = work.path().join("package.zip");
        download_package(call.downloads, url, &zip).await?;
        let scratch = unpack(&zip)?;
        let target_dir = call.target.mods_dir.join(format!("{owner}-{name}"));
        crate::util::remove_path(&target_dir);
        move_tree(scratch.path(), &target_dir)?;
        installed.push(format!("{owner}-{name} {number}"));
        Ok((seen, installed))
    })
}
