//! Modrinth projects and their versions. The version is chosen here (a pinned one must fit the server, else the newest release),
//! and the file is the primary one, with its SHA-512 checked by the installer. Nothing is downloaded here.

use serde_json::Value;

use crate::context::{given, Ctx};
use crate::error::ModError;
use crate::net::{api_client, api_json, Failure};
use crate::sources::{BoxFuture, DepRef, FileSpec, ModSource, Resolved, SearchHit, Side};
use crate::util::{parse_iso_millis, query_string, utf16_len};

const HOSTS: [&str; 3] = ["modrinth.com", "api.modrinth.com", "cdn.modrinth.com"];
const FAILED: Failure = Failure {
    code: "modrinth_failed",
    label: "Modrinth",
    auth: false,
};

pub struct Modrinth;

/// A project slug: letters, digits, underscores and dashes, 1 to 64 characters.
fn is_slug(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn bad_ref() -> ModError {
    ModError::bad("bad_ref", "That isn't a Modrinth project.")
}

fn incomplete(slug: &str) -> ModError {
    ModError::bad(
        "bad_answer",
        format!("Modrinth's answer for {slug} is incomplete."),
    )
}

/// A reference is a slug, or a slug and a version: "sodium" or "sodium@0.5.8".
fn parse_ref(reference: &str) -> Result<(String, Option<String>), ModError> {
    let (slug, version) = match reference.find('@') {
        Some(at) => (&reference[..at], Some(&reference[at + 1..])),
        None => (reference, None),
    };
    if !is_slug(slug) {
        return Err(bad_ref());
    }
    if let Some(v) = version {
        if v.is_empty() || v.len() > 100 {
            return Err(bad_ref());
        }
    }
    Ok((slug.to_owned(), version.map(str::to_owned)))
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn array_has(value: &Value, key: &str, wanted: &str) -> bool {
    match value.get(key).and_then(Value::as_array) {
        Some(items) => items.iter().any(|i| i.as_str() == Some(wanted)),
        None => true, // a missing list doesn't rule a version out
    }
}

/// The publish time of a version, or None when it doesn't read as one (such a version is never the newest).
fn published(version: &Value) -> Option<i64> {
    str_field(version, "date_published").and_then(parse_iso_millis)
}

/// Picks the version to install. A pinned version must fit the server; otherwise the newest release, else the newest of any type.
fn choose_version<'v>(
    list: &'v [Value],
    slug: &str,
    pinned: Option<&str>,
    loader: Option<&str>,
    game_version: Option<&str>,
) -> Result<&'v Value, ModError> {
    let fits = |v: &Value| {
        loader.is_none_or(|l| array_has(v, "loaders", l))
            && game_version.is_none_or(|g| array_has(v, "game_versions", g))
    };
    let candidates: Vec<&Value> = list
        .iter()
        .filter(|v| {
            v.is_object()
                && str_field(v, "version_number").is_some()
                && v.get("files").is_some_and(Value::is_array)
                && fits(v)
        })
        .collect();
    if let Some(pin) = pinned {
        return candidates
            .into_iter()
            .find(|v| str_field(v, "version_number") == Some(pin))
            .ok_or_else(|| {
                ModError::new(
                    "not_found",
                    404,
                    format!("Modrinth has no version {pin} of {slug} that fits this server."),
                )
            });
    }
    if candidates.is_empty() {
        return Err(ModError::new(
            "no_matching_version",
            404,
            format!("No version of {slug} fits this server."),
        ));
    }
    let releases: Vec<&Value> = candidates
        .iter()
        .copied()
        .filter(|v| str_field(v, "version_type") == Some("release"))
        .collect();
    let pool = if releases.is_empty() {
        candidates
    } else {
        releases
    };
    pool.into_iter()
        .reduce(|best, v| {
            if published(v) > published(best) {
                v
            } else {
                best
            }
        })
        .ok_or_else(|| {
            ModError::new(
                "no_matching_version",
                404,
                format!("No version of {slug} fits this server."),
            )
        })
}

/// The primary file of a version, with the SHA-512 Modrinth gives it. Every field the installer needs must be there.
fn file_of(version: &Value, slug: &str) -> Result<FileSpec, ModError> {
    let files = version
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| incomplete(slug))?;
    let file = files
        .iter()
        .find(|f| f.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| files.first())
        .ok_or_else(|| incomplete(slug))?;
    let url = str_field(file, "url").ok_or_else(|| incomplete(slug))?;
    let name = str_field(file, "filename").ok_or_else(|| incomplete(slug))?;
    let sha512 = file
        .get("hashes")
        .and_then(|h| h.get("sha512"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 128 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| incomplete(slug))?;
    let size = file
        .get("size")
        .and_then(Value::as_u64)
        .filter(|s| *s < (1u64 << 53));
    Ok(FileSpec {
        url: url.to_owned(),
        name: name.to_owned(),
        size,
        sha1: None,
        sha256: None,
        sha512: Some(sha512.to_ascii_lowercase()),
    })
}

/// A GET of one Modrinth answer. `not_found` is the message for a 404.
async fn get(
    ctx: &Ctx,
    base: &str,
    path_and_query: &str,
    not_found: &str,
) -> Result<Value, ModError> {
    let client = api_client(ctx, base)?;
    api_json(
        &client,
        &format!("{base}{path_and_query}"),
        &[],
        not_found,
        FAILED,
    )
    .await
}

impl ModSource for Modrinth {
    fn id(&self) -> &'static str {
        "modrinth"
    }

    fn label(&self) -> &'static str {
        "Modrinth"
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
            let (slug, pinned) = parse_ref(reference)?;
            let base = ctx.endpoints.modrinth.as_str();
            let missing = format!("Modrinth has no project {slug}.");

            let project = get(ctx, base, &format!("/project/{slug}"), &missing).await?;
            if !project.is_object() || str_field(&project, "title").is_none() {
                return Err(incomplete(&slug));
            }

            let loaders_json =
                given(ctx.loader.as_deref()).map(|l| serde_json::json!([l]).to_string());
            let games_json =
                given(ctx.game_version.as_deref()).map(|g| serde_json::json!([g]).to_string());
            let mut pairs: Vec<(&str, &str)> = Vec::new();
            if let Some(json) = &loaders_json {
                pairs.push(("loaders", json.as_str()));
            }
            if let Some(json) = &games_json {
                pairs.push(("game_versions", json.as_str()));
            }
            let query = query_string(&pairs);
            let list = get(
                ctx,
                base,
                &format!("/project/{slug}/version?{query}"),
                &missing,
            )
            .await?;
            let list = list.as_array().ok_or_else(|| incomplete(&slug))?;

            let chosen = choose_version(
                list,
                &slug,
                pinned.as_deref(),
                given(ctx.loader.as_deref()),
                given(ctx.game_version.as_deref()),
            )?;
            // Only the required dependencies are installed. A dependency that doesn't read as a slug or id is dropped.
            let dependencies = chosen
                .get("dependencies")
                .and_then(Value::as_array)
                .map(|deps| {
                    deps.iter()
                        .filter(|d| str_field(d, "dependency_type") == Some("required"))
                        .filter_map(|d| str_field(d, "project_id"))
                        .filter(|id| is_slug(id))
                        .map(|id| DepRef {
                            source: "modrinth".to_owned(),
                            reference: id.to_owned(),
                        })
                        .collect()
                })
                .unwrap_or_default();

            let side = if str_field(&project, "server_side") == Some("unsupported") {
                Side::Client
            } else if str_field(&project, "client_side") == Some("unsupported") {
                Side::Server
            } else {
                Side::Both
            };
            let version_number = str_field(chosen, "version_number").unwrap_or("").to_owned();
            let file = file_of(chosen, &slug)?;

            Ok(Resolved {
                source: "modrinth".to_owned(),
                reference: match &pinned {
                    Some(v) => format!("{slug}@{v}"),
                    None => slug.clone(),
                },
                name: str_field(&project, "title").unwrap_or("").to_owned(),
                version: version_number,
                side,
                files: vec![file],
                dependencies,
            })
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, ModError>> {
        Box::pin(async move {
            let text = query.trim();
            if text.is_empty() || utf16_len(text) > 100 {
                return Err(ModError::bad(
                    "bad_query",
                    "Type 1 to 100 characters to search for.",
                ));
            }
            let mut facets: Vec<Vec<String>> = vec![vec!["project_type:mod".to_owned()]];
            if let Some(loader) = given(ctx.loader.as_deref()) {
                facets.push(vec![format!("categories:{loader}")]);
            }
            if let Some(game) = given(ctx.game_version.as_deref()) {
                facets.push(vec![format!("versions:{game}")]);
            }
            let facets_json = serde_json::to_string(&facets).unwrap_or_default();
            let params = query_string(&[
                ("query", text),
                ("limit", "10"),
                ("facets", facets_json.as_str()),
            ]);
            let answer = get(
                ctx,
                &ctx.endpoints.modrinth,
                &format!("/search?{params}"),
                "Modrinth has no search results.",
            )
            .await?;
            let hits = answer
                .get("hits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(hits
                .iter()
                .filter(|h| h.is_object())
                .filter_map(|h| {
                    str_field(h, "slug")
                        .filter(|s| is_slug(s))
                        .map(|slug| (h, slug))
                })
                .take(10)
                .map(|(h, slug)| SearchHit {
                    source: "modrinth".to_owned(),
                    reference: slug.to_owned(),
                    name: str_field(h, "title").unwrap_or(slug).to_owned(),
                    description: str_field(h, "description")
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect(),
                })
                .collect())
        })
    }
}
