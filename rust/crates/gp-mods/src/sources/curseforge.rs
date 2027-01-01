//! CurseForge projects and files. The API key comes from the caller's context and goes in a header to the API host only. A file
//! whose author blocks downloads from outside CurseForge has no address, and the next file is not taken in its place.

use serde_json::Value;

use crate::context::{given, Ctx};
use crate::error::ModError;
use crate::net::{api_client, api_json, Failure};
use crate::sources::{BoxFuture, DepRef, FileSpec, ModSource, Resolved, Side};
use crate::util::{parse_iso_millis, query_string};

/// Minecraft's game id. A context may name another one.
const GAME_ID_DEFAULT: u32 = 432;
/// The release type CurseForge uses for a release.
const RELEASE_TYPE_RELEASE: u64 = 1;
/// The relation CurseForge uses for a required dependency.
const RELATION_REQUIRED: u64 = 3;
/// The hash algorithm CurseForge uses for SHA-1.
const HASH_SHA1: u64 = 1;
/// The loader ids CurseForge filters files by. A loader not listed here is not sent, so nothing is filtered by it.
const LOADER_TYPES: [(&str, u32); 4] = [("forge", 1), ("fabric", 4), ("quilt", 5), ("neoforge", 6)];
pub(crate) const HOSTS: [&str; 5] = [
    "curseforge.com",
    "www.curseforge.com",
    "api.curseforge.com",
    "edge.forgecdn.net",
    "mediafilez.forgecdn.net",
];
const FAILED: Failure = Failure {
    code: "curseforge_failed",
    label: "CurseForge",
    auth: true,
};

pub struct CurseForge;

/// A slug: lower-case letters, digits and dashes, starting with a letter or digit, 64 characters at most.
fn is_slug(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !text.starts_with('-')
}

/// One to nine digits.
fn is_numeric(text: &str) -> bool {
    (1..=9).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

fn bad_ref() -> ModError {
    ModError::bad("bad_ref", "That isn't a CurseForge project.")
}

fn incomplete(label: &str) -> ModError {
    ModError::new(
        "curseforge_failed",
        502,
        format!("CurseForge's answer for {label} is incomplete."),
    )
}

/// A reference is a slug or a numeric id, optionally followed by "@" and a file id.
fn parse_ref(reference: &str) -> Result<(String, Option<u64>), ModError> {
    let (project, file) = match reference.find('@') {
        Some(at) => (&reference[..at], Some(&reference[at + 1..])),
        None => (reference, None),
    };
    if !is_numeric(project) && !is_slug(project) {
        return Err(bad_ref());
    }
    let file = match file {
        None => None,
        Some(f) if (1..=12).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            Some(f.parse::<u64>().map_err(|_| bad_ref())?)
        }
        Some(_) => return Err(bad_ref()),
    };
    Ok((project.to_owned(), file))
}

fn int_field(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// A project's id and name, from an answer that must carry both. The name falls back to what was asked for.
fn checked_project(answer: Option<&Value>, label: &str) -> Result<(u64, String), ModError> {
    let project = answer
        .filter(|m| m.is_object())
        .ok_or_else(|| incomplete(label))?;
    let id = int_field(project, "id")
        .filter(|id| *id > 0 && *id < (1u64 << 53))
        .ok_or_else(|| incomplete(label))?;
    let name = str_field(project, "name")
        .filter(|n| !n.is_empty())
        .unwrap_or(label)
        .to_owned();
    Ok((id, name))
}

/// A GET to the CurseForge API, with the key in its header and no other host allowed.
async fn cf_get(ctx: &Ctx, path_and_query: &str, not_found: &str) -> Result<Value, ModError> {
    let key = ctx.cf_key().ok_or_else(|| {
        ModError::bad(
            "needs_api_key",
            "Add a CurseForge key in Settings to install from CurseForge.",
        )
    })?;
    let client = api_client(ctx, &ctx.endpoints.curseforge)?;
    let url = format!("{}{path_and_query}", ctx.endpoints.curseforge);
    api_json(
        &client,
        &url,
        &[("Accept", "application/json"), ("x-api-key", key)],
        not_found,
        FAILED,
    )
    .await
}

/// The game id sent in a search: the context's, when it is digits, else Minecraft's.
fn game_id_of(ctx: &Ctx) -> String {
    ctx.curseforge_game_id
        .unwrap_or(GAME_ID_DEFAULT)
        .to_string()
}

/// A project by numeric id, or by slug through the search (the one whose slug is exactly the one asked for).
async fn project_of(ctx: &Ctx, project: &str) -> Result<(u64, String), ModError> {
    let missing = format!("CurseForge has no project {project}.");
    if is_numeric(project) {
        let answer = cf_get(ctx, &format!("/mods/{project}"), &missing).await?;
        return checked_project(answer.get("data"), project);
    }
    let game_id = game_id_of(ctx);
    let query = query_string(&[("gameId", game_id.as_str()), ("slug", project)]);
    let answer = cf_get(ctx, &format!("/mods/search?{query}"), &missing).await?;
    let found = answer
        .get("data")
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|m| m.is_object() && str_field(m, "slug") == Some(project))
        });
    match found {
        Some(m) => checked_project(Some(m), project),
        None => Err(ModError::new("not_found", 404, missing)),
    }
}

/// The files CurseForge lists for a project, narrowed to the game version and loader the server runs. A file with no id, no
/// name, or marked unavailable is left out here, so nothing after this point can pick it.
async fn files_of(ctx: &Ctx, project_id: u64) -> Result<Vec<Value>, ModError> {
    let loader_id: Option<String> = given(ctx.loader.as_deref())
        .and_then(|loader| LOADER_TYPES.iter().find(|(name, _)| *name == loader))
        .map(|(_, id)| id.to_string());
    let mut pairs: Vec<(&str, &str)> = vec![("pageSize", "50")];
    if let Some(game) = given(ctx.game_version.as_deref()) {
        pairs.push(("gameVersion", game));
    }
    if let Some(id) = &loader_id {
        pairs.push(("modLoaderType", id.as_str()));
    }
    let query = query_string(&pairs);
    let not_found = format!("CurseForge has no files for project {project_id}.");
    let answer = cf_get(
        ctx,
        &format!("/mods/{project_id}/files?{query}"),
        &not_found,
    )
    .await?;
    let list = answer
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ModError::new(
                "curseforge_failed",
                502,
                "CurseForge sent a file list this panel can't read.",
            )
        })?;
    Ok(list
        .iter()
        .filter(|f| {
            f.is_object()
                && int_field(f, "id").is_some()
                && str_field(f, "fileName").is_some_and(|n| !n.is_empty())
                && f.get("isAvailable").and_then(Value::as_bool) != Some(false)
        })
        .cloned()
        .collect())
}

/// The file to install. A pinned file must be in the list; otherwise a release is preferred, then the newest file of any type.
fn choose_file(files: &[Value], pinned: Option<u64>, label: &str) -> Result<Value, ModError> {
    if let Some(id) = pinned {
        return files
            .iter()
            .find(|f| int_field(f, "id") == Some(id))
            .cloned()
            .ok_or_else(|| {
                ModError::new(
                    "not_found",
                    404,
                    format!("CurseForge has no file {id} of {label} that fits this server."),
                )
            });
    }
    let releases: Vec<&Value> = files
        .iter()
        .filter(|f| int_field(f, "releaseType") == Some(RELEASE_TYPE_RELEASE))
        .collect();
    let pool: Vec<&Value> = if releases.is_empty() {
        files.iter().collect()
    } else {
        releases
    };
    pool.into_iter()
        .reduce(|best, f| {
            if published(f) > published(best) {
                f
            } else {
                best
            }
        })
        .cloned()
        .ok_or_else(|| {
            ModError::new(
                "no_matching_version",
                404,
                format!("No file of {label} fits this server."),
            )
        })
}

fn published(file: &Value) -> Option<i64> {
    str_field(file, "fileDate").and_then(parse_iso_millis)
}

/// The SHA-1 the listing gives the file, lower-case, when it gives one that reads as one.
fn sha1_of(file: &Value) -> Option<String> {
    file.get("hashes")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|h| {
            let algo = int_field(h, "algo")?;
            let value = str_field(h, "value")?;
            (algo == HASH_SHA1 && value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| value.to_ascii_lowercase())
        })
}

/// A file tagged Client and not Server is for players only.
fn is_client_only(file: &Value) -> bool {
    let tags: Vec<&str> = file
        .get("gameVersions")
        .and_then(Value::as_array)
        .map(|t| t.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    tags.contains(&"Client") && !tags.contains(&"Server")
}

impl ModSource for CurseForge {
    fn id(&self) -> &'static str {
        "curseforge"
    }

    fn label(&self) -> &'static str {
        "CurseForge"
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
            let (asked, pinned) = parse_ref(reference)?;
            if ctx.cf_key().is_none() {
                return Err(ModError::bad(
                    "needs_api_key",
                    "Add a CurseForge key in Settings to install from CurseForge.",
                ));
            }

            let (project_id, project_name) = project_of(ctx, &asked).await?;
            let files = files_of(ctx, project_id).await?;
            let chosen = choose_file(&files, pinned, &project_name)?;

            // A file whose author doesn't allow downloads from outside CurseForge has no address.
            let url = match chosen.get("downloadUrl") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(incomplete(&project_name)),
            };
            let url = url.ok_or_else(|| {
                ModError::new(
                    "third_party_blocked",
                    409,
                    format!(
                        "The author of {project_name} doesn't allow downloads from outside CurseForge. Get it from https://www.curseforge.com/projects/{project_id} and upload it instead."
                    ),
                )
            })?;

            let file_name = str_field(&chosen, "fileName").unwrap_or("").to_owned();
            let file = FileSpec {
                url,
                name: file_name.clone(),
                size: int_field(&chosen, "fileLength").filter(|s| *s < (1u64 << 53)),
                sha1: sha1_of(&chosen),
                ..FileSpec::default()
            };
            let side = if is_client_only(&chosen) {
                Side::Client
            } else {
                Side::Both
            };

            let dependencies = chosen
                .get("dependencies")
                .and_then(Value::as_array)
                .map(|deps| {
                    deps.iter()
                        .filter(|d| int_field(d, "relationType") == Some(RELATION_REQUIRED))
                        .filter_map(|d| int_field(d, "modId"))
                        .filter(|id| *id > 0 && *id <= 999_999_999)
                        .map(|id| DepRef {
                            source: "curseforge".to_owned(),
                            reference: id.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();

            let version = match str_field(&chosen, "displayName").filter(|d| !d.is_empty()) {
                Some(display) => display.to_owned(),
                None => file_name,
            };
            Ok(Resolved {
                source: "curseforge".to_owned(),
                reference: match pinned {
                    None => asked,
                    Some(file) => format!("{asked}@{file}"),
                },
                name: project_name,
                version,
                side,
                files: vec![file],
                dependencies,
            })
        })
    }
}
