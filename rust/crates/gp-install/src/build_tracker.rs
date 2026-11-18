//! Build tracking: the installed build (from Steam's app manifest), the latest build on a branch (from
//! `app_info_print`), and the record of the last build seen. Port of `src/server/services/buildTracker.js`.
//!
//! ADR-013 fix: the record and every lookup are keyed by app id *and* branch, and a server is checked against its own
//! branch (default `public`). Node keys the record by app id alone and always reads `public`.
//!
//! File format: `data/state/build-versions.json`, a flat object. Node writes `{ "<appId>": "<buildId>" }` with two-space
//! indentation and no trailing newline. Rust adds `"<appId>:<branch>"` keys and keeps the plain `"<appId>"` key in
//! step for the `public` branch, because Node's reader looks only at that key. Node keeps unknown keys when it writes,
//! so both sides can share the file.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use gp_core::error::Error as CoreError;
use serde_json::{Map, Value};

use crate::steamcmd::{self, RunOptions, SteamError};

/// The check's own limit (Node: 5 minutes, then the process is ended).
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The app info dump can be large; this is far above any real one.
const APP_INFO_LIMIT: usize = 16 * 1024 * 1024;

/// A boxed future, for the object-safe [`AppInfoSource`] trait.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Failures of the build tracker.
#[derive(Debug)]
pub enum BuildError {
    /// SteamCMD could not answer (could not start, timed out, cancelled).
    Steam(SteamError),
    /// SteamCMD answered with a non-zero exit code.
    Exited(Option<i32>),
    /// The state file could not be read or written.
    Storage(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Steam(err) => write!(f, "{err}"),
            Self::Exited(Some(code)) => write!(f, "steamcmd exited with code {code}"),
            Self::Exited(None) => f.write_str("steamcmd was stopped by a signal"),
            Self::Storage(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for BuildError {}

impl From<CoreError> for BuildError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err.to_string())
    }
}

/// Where the `app_info_print` dump comes from. The real one runs SteamCMD; tests supply text.
pub trait AppInfoSource: Send + Sync {
    /// The `app_info_print` output for `app_id`, asked of the SteamCMD at `exe`.
    fn app_info(&self, exe: &Path, app_id: u32) -> BoxFuture<'_, Result<String, BuildError>>;
}

/// The real source: runs SteamCMD with the build-check arguments.
pub struct SteamCmdAppInfo {
    pub timeout: Duration,
}

impl Default for SteamCmdAppInfo {
    fn default() -> Self {
        Self {
            timeout: QUERY_TIMEOUT,
        }
    }
}

impl AppInfoSource for SteamCmdAppInfo {
    fn app_info(&self, exe: &Path, app_id: u32) -> BoxFuture<'_, Result<String, BuildError>> {
        let exe = exe.to_path_buf();
        let timeout = self.timeout;
        Box::pin(async move {
            let mut options = RunOptions::new(timeout);
            options.transcript_limit = APP_INFO_LIMIT;
            let args = steamcmd::app_info_args(app_id);
            let output = steamcmd::run(&exe, &args, &mut options)
                .await
                .map_err(BuildError::Steam)?;
            match output.exit_code {
                Some(0) => Ok(output.transcript),
                code => Err(BuildError::Exited(code)),
            }
        })
    }
}

/// A server as the build check sees it: the fields it reads from its `servers.json` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedServer {
    pub name: String,
    /// `updateAppId`, as stored (digits).
    pub update_app_id: Option<String>,
    /// `updateBranch`, as stored.
    pub update_branch: Option<String>,
    /// `steamCmdPath`, as recorded by the server.
    pub steam_cmd_path: Option<PathBuf>,
}

/// A remote build that differs from the last one seen on its branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildChange {
    pub app_id: u32,
    pub branch: String,
    pub old_build_id: String,
    pub new_build_id: String,
}

/// The result of one check. Nothing here is recorded as seen; see [`mark_seen`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CheckReport {
    pub changes: Vec<BuildChange>,
    /// Problems with individual apps. The check goes on with the others.
    pub warnings: Vec<String>,
}

/// An app id as the build check accepts it: 1 to 10 digits.
pub fn parse_app_id(text: &str) -> Option<u32> {
    let digits = (1..=10).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    if digits {
        text.parse().ok()
    } else {
        None
    }
}

/// The key for an app id on a branch in the state file.
pub fn state_key(app_id: u32, branch: &str) -> String {
    format!("{app_id}:{branch}")
}

/// Reads the state file. A missing or unreadable file is an empty record (Node does the same).
pub fn read_state(path: &Path) -> Map<String, Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
        Err(_) => Map::new(),
    }
}

/// The last build seen for an app id on a branch. A `public` baseline written by Node under the plain app id is used
/// when the branch key is not there yet.
pub fn baseline(state: &Map<String, Value>, app_id: u32, branch: &str) -> Option<String> {
    let text = |key: &str| state.get(key).and_then(Value::as_str).map(str::to_string);
    text(&state_key(app_id, branch)).or_else(|| {
        if branch == "public" {
            text(&app_id.to_string())
        } else {
            None
        }
    })
}

/// Records a build for an app id on a branch in memory. The `public` branch also updates the plain app id key that
/// Node reads.
pub fn record_seen(state: &mut Map<String, Value>, app_id: u32, branch: &str, build_id: &str) {
    state.insert(
        state_key(app_id, branch),
        Value::String(build_id.to_string()),
    );
    if branch == "public" {
        state.insert(app_id.to_string(), Value::String(build_id.to_string()));
    }
}

/// Writes the state file atomically in Node's layout (two-space indent, no trailing newline).
pub fn write_state(path: &Path, state: &Map<String, Value>) -> Result<(), BuildError> {
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    serde::Serialize::serialize(state, &mut serializer)
        .map_err(|err| BuildError::Storage(err.to_string()))?;
    gp_fs::atomic::write_atomic(path, &bytes, false)
        .map_err(|err| BuildError::Storage(err.to_string()))
}

/// Records a build as seen, after the caller has acted on it (Node's `markBuildIdSeen`).
pub fn mark_seen(path: &Path, app_id: u32, branch: &str, build_id: &str) -> Result<(), BuildError> {
    let mut state = read_state(path);
    record_seen(&mut state, app_id, branch, build_id);
    write_state(path, &state)
}

/// The build a server's install is on, from `steamapps/appmanifest_<app>.acf` (Node's `readInstalledBuild`). None when
/// the app id is not plain digits, or the manifest cannot be read.
pub fn installed_build(install_dir: &Path, app_id: &str) -> Option<String> {
    if app_id.is_empty() || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let path = install_dir
        .join("steamapps")
        .join(format!("appmanifest_{app_id}.acf"));
    let text = std::fs::read_to_string(path).ok()?;
    let entries = vdf::parse(&text).ok()?;
    let build = vdf::find_first(&entries, "buildid")?.text()?;
    (!build.is_empty() && build.bytes().all(|b| b.is_ascii_digit())).then(|| build.to_string())
}

/// The build on a branch from an `app_info_print` dump: `depots` -> `branches` -> `<branch>` -> `buildid`. The search is
/// scoped that way, so depot build ids and other branches are never matched (Node's comment says the same).
pub fn branch_build_id(app_info: &str, branch: &str) -> Option<String> {
    let entries = vdf::parse(app_info).ok()?;
    branch_in(&entries, branch)
}

fn branch_in(entries: &[(String, vdf::Vdf)], branch: &str) -> Option<String> {
    let direct = vdf::lookup(entries, "depots")
        .and_then(|depots| depots.children())
        .and_then(|depots| vdf::lookup(depots, "branches"))
        .and_then(|branches| branches.children())
        .and_then(|branches| vdf::lookup(branches, branch))
        .and_then(|b| b.children())
        .and_then(|b| vdf::lookup(b, "buildid"))
        .and_then(vdf::Vdf::text)
        .filter(|build| !build.is_empty() && build.bytes().all(|c| c.is_ascii_digit()));
    if let Some(build) = direct {
        return Some(build.to_string());
    }
    // The dump is normally wrapped in one object named after the app; look one level down as well.
    entries
        .iter()
        .filter_map(|(_, value)| value.children())
        .find_map(|children| branch_in(children, branch))
}

/// Checks every distinct (app id, branch) among the servers with an app id and a SteamCMD path.
///
/// A key seen for the first time is recorded as the baseline and is not a change (Node does the same, so turning the
/// check on does not report every server as updated). A key whose build differs from the baseline is a change. Changes
/// are not recorded; the caller calls [`mark_seen`] once it has acted on one.
pub async fn check_for_updates(
    source: &dyn AppInfoSource,
    state_path: &Path,
    servers: &[TrackedServer],
    managed_exe: &Path,
) -> Result<CheckReport, BuildError> {
    let mut state = read_state(state_path);
    let mut report = CheckReport::default();
    let mut dirty = false;
    let mut seen: HashSet<(u32, String)> = HashSet::new();

    for server in servers {
        let (Some(app_text), Some(_)) = (&server.update_app_id, &server.steam_cmd_path) else {
            continue;
        };
        let Some(app_id) = parse_app_id(app_text) else {
            report.warnings.push(format!(
                "Skipped {}: its update app id \"{app_text}\" is not a Steam app id.",
                server.name
            ));
            continue;
        };
        let branch = steamcmd::effective_branch(server.update_branch.as_deref()).to_string();
        if !seen.insert((app_id, branch.clone())) {
            continue;
        }

        let exe = steamcmd::resolve_exe(server.steam_cmd_path.as_deref(), managed_exe);
        let output = match source.app_info(&exe, app_id).await {
            Ok(output) => output,
            Err(err) => {
                report.warnings.push(format!(
                    "Failed checking appId {app_id} on {branch} ({}): {err}",
                    server.name
                ));
                continue;
            }
        };
        let Some(build) = branch_build_id(&output, &branch) else {
            report.warnings.push(format!(
                "Could not parse the {branch} buildid for appId {app_id} ({})",
                server.name
            ));
            continue;
        };
        match baseline(&state, app_id, &branch) {
            None => {
                record_seen(&mut state, app_id, &branch, &build);
                dirty = true;
            }
            Some(old) if old != build => report.changes.push(BuildChange {
                app_id,
                branch,
                old_build_id: old,
                new_build_id: build,
            }),
            Some(_) => {}
        }
    }

    if dirty {
        write_state(state_path, &state)?;
    }
    Ok(report)
}

/// A small VDF (Valve Data Format) reader: quoted keys and values, nested `{ }` objects, and `//`-free text.
/// Lines that start with anything other than a quote or a brace are skipped, which covers the `AppID : ...` header
/// that `app_info_print` puts before the dump.
pub mod vdf {
    /// One VDF value: text, or an object with its entries in file order (duplicate keys are kept).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Vdf {
        Text(String),
        Children(Vec<(String, Vdf)>),
    }

    impl Vdf {
        pub fn text(&self) -> Option<&str> {
            match self {
                Self::Text(text) => Some(text),
                Self::Children(_) => None,
            }
        }

        pub fn children(&self) -> Option<&[(String, Vdf)]> {
            match self {
                Self::Children(entries) => Some(entries),
                Self::Text(_) => None,
            }
        }
    }

    /// A malformed document, with a short reason.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct VdfError(pub String);

    const MAX_DEPTH: usize = 64;

    /// The top-level entries of a document.
    pub fn parse(text: &str) -> Result<Vec<(String, Vdf)>, VdfError> {
        let mut lexer = Lexer::new(text);
        let entries = parse_entries(&mut lexer, 0)?;
        match lexer.next_token()? {
            None => Ok(entries),
            Some(_) => Err(VdfError("unexpected '}' at the top level".into())),
        }
    }

    /// The first entry called `key` (case-insensitive), in this list.
    pub fn lookup<'a>(entries: &'a [(String, Vdf)], key: &str) -> Option<&'a Vdf> {
        entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// The first text value called `key` anywhere in the tree, depth first (the way Node's regex search finds
    /// `"buildid"` in an app manifest).
    pub fn find_first<'a>(entries: &'a [(String, Vdf)], key: &str) -> Option<&'a Vdf> {
        for (k, value) in entries {
            if k.eq_ignore_ascii_case(key) {
                if let Vdf::Text(_) = value {
                    return Some(value);
                }
            }
            if let Vdf::Children(children) = value {
                if let Some(found) = find_first(children, key) {
                    return Some(found);
                }
            }
        }
        None
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Token {
        Text(String),
        Open,
        Close,
    }

    struct Lexer<'a> {
        bytes: &'a [u8],
        pos: usize,
        line_start: bool,
    }

    impl<'a> Lexer<'a> {
        fn new(text: &'a str) -> Self {
            Self {
                bytes: text.as_bytes(),
                pos: 0,
                line_start: true,
            }
        }

        fn next_token(&mut self) -> Result<Option<Token>, VdfError> {
            loop {
                let Some(&byte) = self.bytes.get(self.pos) else {
                    return Ok(None);
                };
                match byte {
                    b'\n' => {
                        self.line_start = true;
                        self.pos += 1;
                    }
                    b' ' | b'\t' | b'\r' => self.pos += 1,
                    b'{' => {
                        self.line_start = false;
                        self.pos += 1;
                        return Ok(Some(Token::Open));
                    }
                    b'}' => {
                        self.line_start = false;
                        self.pos += 1;
                        return Ok(Some(Token::Close));
                    }
                    b'"' => {
                        self.line_start = false;
                        return self.quoted().map(|s| Some(Token::Text(s)));
                    }
                    _ => {
                        if self.line_start {
                            // Free text outside any quote (the app info header): skip the line.
                            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                                self.pos += 1;
                            }
                        } else {
                            return Err(VdfError(format!(
                                "unexpected character at byte {}",
                                self.pos
                            )));
                        }
                    }
                }
                if !matches!(byte, b'\n' | b' ' | b'\t' | b'\r') {
                    // A character that did not start a token leaves the line-start state.
                    self.line_start = false;
                }
            }
        }

        fn quoted(&mut self) -> Result<String, VdfError> {
            self.pos += 1; // opening quote
            let mut out: Vec<u8> = Vec::new();
            loop {
                let Some(&byte) = self.bytes.get(self.pos) else {
                    return Err(VdfError("unterminated string".into()));
                };
                self.pos += 1;
                match byte {
                    b'"' => break,
                    b'\\' => {
                        let Some(&next) = self.bytes.get(self.pos) else {
                            return Err(VdfError("unterminated escape".into()));
                        };
                        self.pos += 1;
                        match next {
                            b'n' => out.push(b'\n'),
                            b't' => out.push(b'\t'),
                            b'\\' => out.push(b'\\'),
                            b'"' => out.push(b'"'),
                            other => {
                                out.push(b'\\');
                                out.push(other);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            String::from_utf8(out).map_err(|_| VdfError("string is not UTF-8".into()))
        }
    }

    fn parse_entries(lexer: &mut Lexer<'_>, depth: usize) -> Result<Vec<(String, Vdf)>, VdfError> {
        if depth > MAX_DEPTH {
            return Err(VdfError("nested too deeply".into()));
        }
        let mut entries = Vec::new();
        loop {
            // Peek: a closing brace ends this level (the caller checks it), end of text ends the document.
            let save = (lexer.pos, lexer.line_start);
            match lexer.next_token()? {
                None => return Ok(entries),
                Some(Token::Close) => {
                    lexer.pos = save.0;
                    lexer.line_start = save.1;
                    return Ok(entries);
                }
                Some(Token::Open) => return Err(VdfError("object with no key".into())),
                Some(Token::Text(key)) => {
                    let value = match lexer.next_token()? {
                        Some(Token::Text(text)) => Vdf::Text(text),
                        Some(Token::Open) => {
                            let children = parse_entries(lexer, depth + 1)?;
                            match lexer.next_token()? {
                                Some(Token::Close) => Vdf::Children(children),
                                _ => return Err(VdfError(format!("'{key}' is not closed"))),
                            }
                        }
                        _ => return Err(VdfError(format!("'{key}' has no value"))),
                    };
                    entries.push((key, value));
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A real-shaped `app_info_print` dump (trimmed), with a public branch, a beta branch that has a different build,
    /// and depot-level buildids that must not be picked up.
    const APP_INFO: &str = "\
Redirecting stderr to 'C:\\steamcmd\\logs\\stderr.txt'
[  0%] Checking for available updates...
AppID : 412680, change number : 9911122/9911122, last change: 2026-10-02 11:20:05 +0000
\"412680\"
{
\t\"common\"
\t{
\t\t\"name\"\t\t\"The Isle Dedicated Server\"
\t\t\"type\"\t\t\"Tool\"
\t}
\t\"depots\"
\t{
\t\t\"baselanguages\"\t\t\"english\"
\t\t\"413000\"
\t\t{
\t\t\t\"manifests\"
\t\t\t{
\t\t\t\t\"public\"\t\t\"7777777777777777777\"
\t\t\t}
\t\t}
\t\t\"branches\"
\t\t{
\t\t\t\"public\"
\t\t\t{
\t\t\t\t\"buildid\"\t\t\"1234567\"
\t\t\t\t\"timeupdated\"\t\t\"1790000000\"
\t\t\t}
\t\t\t\"evrima\"
\t\t\t{
\t\t\t\t\"buildid\"\t\t\"1239999\"
\t\t\t\t\"description\"\t\t\"Evrima \\\"beta\\\" branch\"
\t\t\t}
\t\t}
\t}
}
";

    const MANIFEST: &str = "\
\"AppState\"
{
\t\"appid\"\t\t\"412680\"
\t\"installdir\"\t\t\"TheIsle\"
\t\"buildid\"\t\t\"1234500\"
\t\"StateFlags\"\t\t\"4\"
}
";

    #[test]
    fn vdf_reads_nested_objects_and_keeps_duplicates() {
        let entries =
            vdf::parse("\"a\" { \"b\" \"1\" \"b\" \"2\" \"c\" { \"d\" \"x\\\\y\" } }").unwrap();
        let a = vdf::lookup(&entries, "A").unwrap().children().unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!(vdf::lookup(a, "b").unwrap().text(), Some("1"));
        let c = vdf::lookup(a, "c").unwrap().children().unwrap();
        assert_eq!(vdf::lookup(c, "d").unwrap().text(), Some("x\\y"));
    }

    #[test]
    fn vdf_skips_the_app_info_header_and_rejects_broken_input() {
        assert!(vdf::parse(APP_INFO).is_ok());
        assert!(vdf::parse("\"a\" { \"b\" \"1\"").is_err(), "not closed");
        assert!(vdf::parse("\"a\"").is_err(), "no value");
        assert!(vdf::parse("}").is_err(), "stray close");
        assert!(vdf::parse("\"unterminated").is_err());
        assert!(vdf::parse(&"{".repeat(200)).is_err(), "too deep");
    }

    #[test]
    fn public_branch_build_is_found_under_depots() {
        assert_eq!(
            branch_build_id(APP_INFO, "public").as_deref(),
            Some("1234567")
        );
    }

    #[test]
    fn beta_branch_build_is_its_own() {
        assert_eq!(
            branch_build_id(APP_INFO, "evrima").as_deref(),
            Some("1239999")
        );
    }

    #[test]
    fn unknown_branch_has_no_build() {
        assert_eq!(branch_build_id(APP_INFO, "public_test_realm"), None);
        assert_eq!(branch_build_id("garbage { ", "public"), None);
    }

    #[test]
    fn depot_manifest_ids_are_not_branch_builds() {
        let no_branches =
            "\"1\" { \"depots\" { \"413000\" { \"manifests\" { \"public\" \"77\" } } } }";
        assert_eq!(branch_build_id(no_branches, "public"), None);
    }

    #[test]
    fn installed_build_comes_from_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("steamapps")).unwrap();
        std::fs::write(
            dir.path().join("steamapps").join("appmanifest_412680.acf"),
            MANIFEST,
        )
        .unwrap();
        assert_eq!(
            installed_build(dir.path(), "412680").as_deref(),
            Some("1234500")
        );
        assert_eq!(installed_build(dir.path(), "1"), None, "no manifest");
        assert_eq!(installed_build(dir.path(), "../412680"), None, "not digits");
        assert_eq!(installed_build(dir.path(), ""), None);
    }

    #[test]
    fn app_ids_and_state_keys() {
        assert_eq!(parse_app_id("412680"), Some(412680));
        assert_eq!(parse_app_id("41268x"), None);
        assert_eq!(parse_app_id(""), None);
        assert_eq!(parse_app_id("12345678901"), None);
        assert_eq!(state_key(412680, "evrima"), "412680:evrima");
    }

    #[test]
    fn baselines_are_per_branch_and_read_node_keys() {
        let mut state = Map::new();
        // Node wrote this before the upgrade.
        state.insert("2430930".into(), Value::String("100".into()));
        assert_eq!(baseline(&state, 2430930, "public").as_deref(), Some("100"));
        assert_eq!(
            baseline(&state, 2430930, "evrima"),
            None,
            "Node's key is public only"
        );

        record_seen(&mut state, 412680, "evrima", "5");
        record_seen(&mut state, 412680, "public", "6");
        assert_eq!(baseline(&state, 412680, "evrima").as_deref(), Some("5"));
        assert_eq!(baseline(&state, 412680, "public").as_deref(), Some("6"));
        assert_eq!(
            state.get("412680").and_then(Value::as_str),
            Some("6"),
            "Node reads this key"
        );
        assert!(state.get("412680").is_some());
    }

    #[test]
    fn state_file_keeps_nodes_layout_and_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("build-versions.json");
        std::fs::write(&path, "{\n  \"2430930\": \"100\",\n  \"note\": 1\n}").unwrap();
        mark_seen(&path, 412680, "public", "6").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "{\n  \"2430930\": \"100\",\n  \"note\": 1,\n  \"412680:public\": \"6\",\n  \"412680\": \"6\"\n}"
        );
    }

    #[test]
    fn a_damaged_state_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("build-versions.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(read_state(&path).is_empty());
        assert!(read_state(&dir.path().join("missing.json")).is_empty());
    }

    /// Serves canned app info per app id and counts the queries.
    struct Canned {
        outputs: Vec<(u32, Result<String, String>)>,
        queries: Mutex<Vec<(u32, PathBuf)>>,
    }

    impl AppInfoSource for Canned {
        fn app_info(&self, exe: &Path, app_id: u32) -> BoxFuture<'_, Result<String, BuildError>> {
            self.queries
                .lock()
                .unwrap()
                .push((app_id, exe.to_path_buf()));
            let found = self
                .outputs
                .iter()
                .find(|(id, _)| *id == app_id)
                .map(|(_, out)| out.clone());
            Box::pin(async move {
                match found {
                    Some(Ok(text)) => Ok(text),
                    Some(Err(message)) => Err(BuildError::Storage(message)),
                    None => Err(BuildError::Exited(Some(1))),
                }
            })
        }
    }

    fn server(name: &str, app: &str, branch: Option<&str>) -> TrackedServer {
        TrackedServer {
            name: name.into(),
            update_app_id: Some(app.into()),
            update_branch: branch.map(str::to_string),
            steam_cmd_path: Some(PathBuf::from("D:\\steamcmd\\steamcmd.exe")),
        }
    }

    fn info(public: &str, beta: &str) -> String {
        format!(
            "\"1\" {{ \"depots\" {{ \"branches\" {{ \"public\" {{ \"buildid\" \"{public}\" }} \"beta\" {{ \"buildid\" \"{beta}\" }} }} }} }}"
        )
    }

    #[tokio::test]
    async fn first_sighting_seeds_and_does_not_report() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("build-versions.json");
        let source = Canned {
            outputs: vec![(1, Ok(info("10", "20")))],
            queries: Mutex::new(Vec::new()),
        };
        let managed = PathBuf::from("D:\\managed\\steamcmd.exe");
        let report = check_for_updates(&source, &state_path, &[server("A", "1", None)], &managed)
            .await
            .unwrap();
        assert!(report.changes.is_empty());
        assert!(report.warnings.is_empty());
        assert_eq!(
            baseline(&read_state(&state_path), 1, "public").as_deref(),
            Some("10")
        );
    }

    #[tokio::test]
    async fn a_build_change_is_reported_per_branch_and_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("build-versions.json");
        let mut state = Map::new();
        record_seen(&mut state, 1, "public", "10");
        record_seen(&mut state, 1, "beta", "20");
        write_state(&state_path, &state).unwrap();

        // The beta server's branch moved; public did not.
        let source = Canned {
            outputs: vec![(1, Ok(info("10", "21")))],
            queries: Mutex::new(Vec::new()),
        };
        let managed = PathBuf::from("D:\\managed\\steamcmd.exe");
        let servers = [
            server("Public", "1", None),
            server("Beta", "1", Some("beta")),
        ];
        let report = check_for_updates(&source, &state_path, &servers, &managed)
            .await
            .unwrap();
        assert_eq!(
            report.changes,
            [BuildChange {
                app_id: 1,
                branch: "beta".into(),
                old_build_id: "20".into(),
                new_build_id: "21".into(),
            }]
        );
        // Nothing recorded until the caller acts on it.
        assert_eq!(
            baseline(&read_state(&state_path), 1, "beta").as_deref(),
            Some("20")
        );
    }

    #[tokio::test]
    async fn two_servers_on_one_app_and_branch_query_once() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("build-versions.json");
        let source = Canned {
            outputs: vec![(1, Ok(info("10", "20")))],
            queries: Mutex::new(Vec::new()),
        };
        let managed = PathBuf::from("D:\\managed\\steamcmd.exe");
        let servers = [
            server("One", "1", None),
            server("Two", "1", Some("public")),
            server("Three", "1", Some("beta")),
        ];
        check_for_updates(&source, &state_path, &servers, &managed)
            .await
            .unwrap();
        let queries = source.queries.lock().unwrap();
        assert_eq!(queries.len(), 2, "public and beta are separate queries");
    }

    #[tokio::test]
    async fn failures_and_unparseable_answers_are_warnings_not_errors() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("build-versions.json");
        let source = Canned {
            outputs: vec![(1, Err("no network".into())), (2, Ok("garbage".into()))],
            queries: Mutex::new(Vec::new()),
        };
        let managed = PathBuf::from("D:\\managed\\steamcmd.exe");
        let servers = [
            server("Down", "1", None),
            server("Odd", "2", None),
            server("Bad id", "x1", None),
            TrackedServer {
                steam_cmd_path: None,
                ..server("No path", "3", None)
            },
        ];
        let report = check_for_updates(&source, &state_path, &servers, &managed)
            .await
            .unwrap();
        assert!(report.changes.is_empty());
        assert_eq!(report.warnings.len(), 3);
        assert!(!state_path.exists(), "nothing seeded");
    }
}
