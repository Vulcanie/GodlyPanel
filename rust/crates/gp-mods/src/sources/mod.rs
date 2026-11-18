//! Mod sources: one registry of the places a mod can come from. A provider reads an answer and says which file to download;
//! it never downloads. The installer does that, through the guarded client, and checks each file before placing it.

pub mod curseforge;
pub mod github;
pub mod modrinth;
pub mod thunderstore;
pub mod url;
pub mod workshop;

use std::future::Future;
use std::pin::Pin;

use crate::context::Ctx;
use crate::error::ModError;
use crate::templates::ServerTarget;

/// The boxed future a provider method returns, so the trait stays object-safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The source ids, in the order Node registers them. Tests and detection rely on this order.
pub const KNOWN_SOURCES: [&str; 6] = [
    "workshop",
    "thunderstore",
    "modrinth",
    "curseforge",
    "github",
    "url",
];

/// Which side of a game a mod is for. "client" mods are for players only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Both,
    Client,
    Server,
}

impl Side {
    /// The text Node writes: "both", "client" or "server".
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Both => "both",
            Side::Client => "client",
            Side::Server => "server",
        }
    }

    /// Reads the text back. Anything else is `Both`, as a missing side is in Node.
    pub fn parse(text: &str) -> Side {
        match text {
            "client" => Side::Client,
            "server" => Side::Server,
            _ => Side::Both,
        }
    }
}

/// One file a mod ships as, with the checksum its source gave for it (at most one of the three is needed to be checked).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileSpec {
    pub url: String,
    pub name: String,
    pub size: Option<u64>,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub sha512: Option<String>,
}

/// A dependency, named the way its own source names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepRef {
    pub source: String,
    pub reference: String,
}

/// What a provider says about one mod: what it is, the newest version it chose, and the files and dependencies to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub source: String,
    pub reference: String,
    pub name: String,
    pub version: String,
    pub side: Side,
    pub files: Vec<FileSpec>,
    pub dependencies: Vec<DepRef>,
}

/// One result of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub source: String,
    pub reference: String,
    pub name: String,
    pub description: String,
}

/// One file of a release a person can choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetInfo {
    pub name: String,
    pub size: Option<u64>,
}

/// What a provider that installs for itself (Workshop, Thunderstore) put in the mods folder: the names, as Node reports them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Installed {
    pub installed: Vec<String>,
}

/// A place a mod can come from. Object-safe: each async method returns a boxed future.
pub trait ModSource: Send + Sync {
    /// The id a reference is stored under: "modrinth", "github", ...
    fn id(&self) -> &'static str;

    /// The name shown to a person.
    fn label(&self) -> &'static str;

    /// The hosts the provider's files may come from. `reference` is given because the direct-link source's host depends on it.
    fn hosts(&self, reference: &str) -> Vec<String>;

    /// The newest version this reference names, with its files and dependencies.
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Resolved, ModError>>;

    /// Search, for the sources that have it.
    fn search<'a>(
        &'a self,
        query: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, ModError>> {
        let id = self.id();
        let _ = (query, ctx);
        Box::pin(async move { Err(ModError::bad("unsupported", format!("{id} has no search."))) })
    }

    /// The files of a release a person can pick from, for the sources that list them.
    fn assets<'a>(
        &'a self,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Vec<AssetInfo>, ModError>> {
        let id = self.id();
        let _ = (reference, ctx);
        Box::pin(async move {
            Err(ModError::bad(
                "unsupported",
                format!("{id} has no file list."),
            ))
        })
    }

    /// True for a source that installs for itself (Steam Workshop, Thunderstore) rather than through `resolve`.
    fn installs_itself(&self) -> bool {
        false
    }

    /// Installs for itself. Only called when `installs_itself` is true.
    fn install<'a>(
        &'a self,
        target: &'a ServerTarget,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Installed, ModError>> {
        let _ = (target, reference, ctx);
        Box::pin(async {
            Err(ModError::bad(
                "unsupported",
                "This source doesn't install by itself.",
            ))
        })
    }
}

static WORKSHOP: workshop::Workshop = workshop::Workshop;
static THUNDERSTORE: thunderstore::Thunderstore = thunderstore::Thunderstore;
static MODRINTH: modrinth::Modrinth = modrinth::Modrinth;
static URL: url::DirectLink = url::DirectLink;
static CURSEFORGE: curseforge::CurseForge = curseforge::CurseForge;
static GITHUB: github::GitHub = github::GitHub;

/// Every provider, in Node's registration order.
pub fn registry() -> [&'static dyn ModSource; 6] {
    let list: [&'static dyn ModSource; 6] = [
        &WORKSHOP,
        &THUNDERSTORE,
        &MODRINTH,
        &URL,
        &CURSEFORGE,
        &GITHUB,
    ];
    list
}

/// The provider with this id, when there is one.
pub fn provider(id: &str) -> Option<&'static dyn ModSource> {
    registry().into_iter().find(|p| p.id() == id)
}
