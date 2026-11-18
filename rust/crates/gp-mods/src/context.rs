//! What a provider call is told about the server and the caller: the game's loader and version, the file types it takes,
//! the API keys, and where the network calls may go. Keys come from the caller here; nothing in this crate reads them from disk.

use std::sync::Arc;

use gp_net::Resolver;

/// The base addresses of the four providers' APIs. The defaults are the real services; the environment variables Node
/// reads (GHP_THUNDERSTORE_API and friends) replace them, which is how the tests point these at stand-in servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub thunderstore: String,
    pub modrinth: String,
    pub curseforge: String,
    pub github: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            thunderstore: "https://thunderstore.io".to_owned(),
            modrinth: "https://api.modrinth.com/v2".to_owned(),
            curseforge: "https://api.curseforge.com/v1".to_owned(),
            github: "https://api.github.com".to_owned(),
        }
    }
}

impl Endpoints {
    /// The defaults, with each replaced by its environment variable when that is set and not empty.
    pub fn from_env() -> Self {
        let mut out = Self::default();
        let read = |name: &str, slot: &mut String| {
            if let Ok(value) = std::env::var(name) {
                if !value.is_empty() {
                    *slot = value;
                }
            }
        };
        read("GHP_THUNDERSTORE_API", &mut out.thunderstore);
        read("GHP_MODRINTH_API", &mut out.modrinth);
        read("GHP_CURSEFORGE_API", &mut out.curseforge);
        read("GHP_GITHUB_API", &mut out.github);
        out
    }
}

/// How the guarded client is allowed to reach the network. Production leaves everything at the default.
#[derive(Clone, Default)]
pub struct NetPolicy {
    /// Test-only: plain http, and the exact loopback address 127.0.0.1, are allowed. Set from GHP_MODSOURCE_ALLOW_LOOPBACK=1.
    pub allow_http_loopback: bool,
    /// Replaces each provider's own host list (the tests' stand-in host). None uses the provider's list.
    pub hosts: Option<Vec<String>>,
    /// Replaces the system resolver (tests). None uses the operating system's.
    pub resolver: Option<Arc<dyn Resolver>>,
}

/// Everything a provider call may need. Cheap to clone.
#[derive(Clone, Default)]
pub struct Ctx {
    /// The game's mod loader (Minecraft: forge, fabric, quilt, neoforge), when it has one.
    pub loader: Option<String>,
    /// The game version the server runs, when the game has one.
    pub game_version: Option<String>,
    /// File types the game takes, as the template lists them (".jar", "archive" for .zip, ...). Empty means the GitHub default.
    pub accepts: Vec<String>,
    /// The one release file a person picked (GitHub), when a release has several that fit.
    pub asset_name: Option<String>,
    /// The person confirmed they trust a pasted direct link (the url source).
    pub trusted: bool,
    /// Largest download in bytes. None uses 512 MiB.
    pub max_download_bytes: Option<u64>,
    /// Dependencies that are already in the folder are skipped instead of failing the install.
    pub skip_installed: bool,
    /// The CurseForge API key, from the caller's settings.
    pub curseforge_api_key: Option<String>,
    /// The CurseForge game id. None uses Minecraft's (432).
    pub curseforge_game_id: Option<u32>,
    /// The GitHub token, sent to GitHub's API only.
    pub github_token: Option<String>,
    pub endpoints: Endpoints,
    pub net: NetPolicy,
}

impl Ctx {
    /// A context with the endpoints and the loopback test switch read from the environment, as Node does.
    pub fn from_env() -> Self {
        let loopback = std::env::var("GHP_MODSOURCE_ALLOW_LOOPBACK").is_ok_and(|v| v == "1");
        Self {
            endpoints: Endpoints::from_env(),
            net: NetPolicy {
                allow_http_loopback: loopback,
                ..NetPolicy::default()
            },
            ..Self::default()
        }
    }

    /// The CurseForge key, when one is set and not empty.
    pub(crate) fn cf_key(&self) -> Option<&str> {
        self.curseforge_api_key.as_deref().filter(|k| !k.is_empty())
    }

    /// The GitHub token, when one is set and not empty.
    pub(crate) fn gh_token(&self) -> Option<&str> {
        self.github_token.as_deref().filter(|t| !t.is_empty())
    }
}

/// A non-empty optional text filter: an unset value is left out of a request, never sent as an empty value.
pub(crate) fn given(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.is_empty())
}
