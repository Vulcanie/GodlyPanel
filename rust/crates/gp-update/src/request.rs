//! The `apply-update` request from the API, checked the way `launchUpdate` (electron/main/updater.cjs) checks it, and turned
//! into the plan that `gp-apply-update` reads (ADR-016 item 5).
//!
//! The `%` rule of the Node version is not needed here: the helper is started as a program, not through `cmd`, so a path
//! with a `%` in it reaches it intact. Everything else is the same, including the messages the user sees.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long the new version gets to say it is up (`healthTimeoutSec` in the Node version).
pub const HEALTH_TIMEOUT_SECS: u64 = 90;

const MALFORMED: &str = "The update request is malformed.";

/// What kind of update: `app` replaces only `resources`; `full` replaces everything except `data` and the secrets folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    App,
    Full,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::App => "app",
            Mode::Full => "full",
        }
    }
}

/// The `plan.json` the helper reads. The field names are the ones `apply-update.ps1` reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub app_dir: PathBuf,
    pub exe_path: PathBuf,
    pub exe_args: Vec<String>,
    pub stage_dir: PathBuf,
    pub mode: Mode,
    pub version: String,
    pub old_version: String,
    pub parent_pid: u32,
    pub data_dir: PathBuf,
    pub log_file: PathBuf,
    pub result_file: PathBuf,
    pub health_file: PathBuf,
    pub cleanup: Vec<PathBuf>,
    pub health_timeout_sec: u64,
}

/// What the request is checked against: the installed app and the process asking for the update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub data_dir: PathBuf,
    /// The installed app's own program.
    pub exe_path: PathBuf,
    pub current_version: String,
    /// The arguments the app was started with; only `--data-dir=` and `--hidden` are kept, as in the Node version.
    pub argv: Vec<String>,
    /// The process the helper waits for (the running app).
    pub pid: u32,
    /// The temporary copy the helper runs from; removed when the update is over.
    pub work_dir: PathBuf,
}

/// Check an `apply-update` request and build the plan. The error is the message the user is shown.
///
/// `request` is the JSON object the shell received: `{ mode, stageDir, version, files[] }`.
pub fn validate(request: &Value, ctx: &Context) -> Result<Plan, String> {
    let mode = match request.get("mode").and_then(Value::as_str) {
        Some("app") => Mode::App,
        Some("full") => Mode::Full,
        _ => return Err(MALFORMED.to_owned()),
    };
    let version = match request.get("version").and_then(Value::as_str) {
        Some(v) if is_valid_version(v) => v.to_owned(),
        _ => return Err("The update's version isn't valid.".to_owned()),
    };

    let updates_dir = ctx.data_dir.join("updates");
    let stage_dir = lexical_normalize(Path::new(
        request
            .get("stageDir")
            .and_then(Value::as_str)
            .unwrap_or(""),
    ));
    let stage_named = stage_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("stage-"));
    if !is_inside(&updates_dir, &stage_dir) || !stage_named {
        return Err("The unpacked update isn't where updates are kept.".to_owned());
    }
    let complete = match mode {
        Mode::App => stage_dir.join("resources").join("app.asar").exists(),
        Mode::Full => {
            stage_dir.join("GodlyPanel.exe").exists()
                || (!cfg!(windows) && stage_dir.join("GodlyPanel").exists())
        }
    };
    if !complete {
        return Err("The unpacked update is incomplete.".to_owned());
    }

    let files: Vec<String> = match request.get("files") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    if files.iter().any(|f| !is_inside(&updates_dir, Path::new(f))) {
        return Err("A downloaded file isn't where updates are kept.".to_owned());
    }

    let app_dir = ctx
        .exe_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let exe_args = ctx
        .argv
        .iter()
        .filter(|a| a.starts_with("--data-dir=") || a.as_str() == "--hidden")
        .cloned()
        .collect();
    let mut cleanup = vec![stage_dir.clone()];
    cleanup.extend(files.iter().map(PathBuf::from));
    cleanup.push(ctx.work_dir.clone());

    Ok(Plan {
        app_dir,
        exe_path: ctx.exe_path.clone(),
        exe_args,
        stage_dir,
        mode,
        version,
        old_version: ctx.current_version.clone(),
        parent_pid: ctx.pid,
        data_dir: ctx.data_dir.clone(),
        log_file: ctx.data_dir.join("logs").join("update.log"),
        result_file: ctx.data_dir.join("state").join("update-result.json"),
        health_file: ctx.data_dir.join("state").join("update-health.json"),
        cleanup,
        health_timeout_sec: HEALTH_TIMEOUT_SECS,
    })
}

/// `^[0-9A-Za-z][0-9A-Za-z.+-]{0,63}$`: a version that cannot carry a path or a space into the plan.
pub fn is_valid_version(version: &str) -> bool {
    version.len() <= 64
        && version
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
}

/// Is `child` strictly inside `parent`? Lexical, like Node's `path.relative`: nothing is read from disk. Windows names
/// compare without case.
pub fn is_inside(parent: &Path, child: &Path) -> bool {
    let parent = components_of(&lexical_normalize(parent));
    let child = components_of(&lexical_normalize(child));
    child.len() > parent.len() && child[..parent.len()] == parent[..]
}

/// Resolve `.` and `..` without touching the disk.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn components_of(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| {
            let text = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                text.to_ascii_lowercase()
            } else {
                text.into_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Scene {
        _root: tempfile::TempDir,
        ctx: Context,
        stage: PathBuf,
    }

    /// A data folder with an unpacked app update in it, and an installed app.
    fn scene(stage_name: &str, populate: impl FnOnce(&Path)) -> Scene {
        let root = tempfile::tempdir().expect("temp dir");
        let data = root.path().join("data");
        let stage = data.join("updates").join(stage_name);
        std::fs::create_dir_all(&stage).expect("stage");
        populate(&stage);
        let ctx = Context {
            data_dir: data,
            exe_path: root.path().join("app").join("GodlyPanel.exe"),
            current_version: "1.0.0".to_owned(),
            argv: vec![
                "--data-dir=D:\\games".to_owned(),
                "--hidden".to_owned(),
                "--other".to_owned(),
            ],
            pid: 4242,
            work_dir: root.path().join("work"),
        };
        Scene {
            _root: root,
            ctx,
            stage,
        }
    }

    fn app_stage(dir: &Path) {
        std::fs::create_dir_all(dir.join("resources")).expect("resources");
        std::fs::write(dir.join("resources").join("app.asar"), b"asar").expect("asar");
    }

    fn full_stage(dir: &Path) {
        std::fs::write(dir.join("GodlyPanel.exe"), b"exe").expect("exe");
    }

    fn request(stage: &Path, mode: &str) -> Value {
        json!({ "mode": mode, "stageDir": stage.to_string_lossy(), "version": "1.1.0", "files": [] })
    }

    fn err(value: Value, s: &Scene) -> String {
        validate(&value, &s.ctx).expect_err("the request should be refused")
    }

    #[test]
    fn an_app_update_gives_a_plan_with_the_files_the_helper_needs() {
        let s = scene("stage-1.1.0", app_stage);
        let zip = s
            .ctx
            .data_dir
            .join("updates")
            .join("GodlyPanel-1.1.0-app.zip");
        let mut req = request(&s.stage, "app");
        req["files"] = json!([zip.to_string_lossy()]);
        let plan = validate(&req, &s.ctx).expect("a good request");
        assert_eq!(plan.mode, Mode::App);
        assert_eq!(plan.version, "1.1.0");
        assert_eq!(plan.old_version, "1.0.0");
        assert_eq!(plan.parent_pid, 4242);
        assert_eq!(
            plan.app_dir,
            s.ctx.exe_path.parent().expect("parent").to_path_buf()
        );
        assert_eq!(
            plan.exe_args,
            vec!["--data-dir=D:\\games".to_owned(), "--hidden".to_owned()],
            "only the two flags are kept"
        );
        assert_eq!(
            plan.log_file,
            s.ctx.data_dir.join("logs").join("update.log")
        );
        assert_eq!(
            plan.result_file,
            s.ctx.data_dir.join("state").join("update-result.json")
        );
        assert_eq!(
            plan.health_file,
            s.ctx.data_dir.join("state").join("update-health.json")
        );
        assert_eq!(plan.health_timeout_sec, 90);
        assert_eq!(
            plan.cleanup,
            vec![s.stage.clone(), zip, s.ctx.work_dir.clone()]
        );
    }

    #[test]
    fn a_full_update_needs_the_exe_and_reads_the_mode_name() {
        let s = scene("stage-1.1.0", full_stage);
        let plan = validate(&request(&s.stage, "full"), &s.ctx).expect("a good request");
        assert_eq!(plan.mode, Mode::Full);
        let stale = scene("stage-1.1.0", app_stage);
        assert_eq!(
            err(request(&stale.stage, "full"), &stale),
            "The unpacked update is incomplete."
        );
    }

    #[test]
    fn a_plan_round_trips_through_the_json_the_helper_reads() {
        let s = scene("stage-1.1.0", app_stage);
        let plan = validate(&request(&s.stage, "app"), &s.ctx).expect("a good request");
        let text = serde_json::to_string(&plan).expect("serialise");
        let value: Value = serde_json::from_str(&text).expect("json");
        for field in [
            "appDir",
            "exePath",
            "exeArgs",
            "stageDir",
            "mode",
            "version",
            "oldVersion",
            "parentPid",
            "dataDir",
            "logFile",
            "resultFile",
            "healthFile",
            "cleanup",
            "healthTimeoutSec",
        ] {
            assert!(value.get(field).is_some(), "plan.json has {field}");
        }
        assert_eq!(value["mode"], "app");
        let back: Plan = serde_json::from_str(&text).expect("read back");
        assert_eq!(back, plan);
    }

    #[test]
    fn malformed_requests_are_refused_with_the_usual_message() {
        let s = scene("stage-1.1.0", app_stage);
        for bad in [
            Value::Null,
            json!("app"),
            json!({}),
            json!({ "mode": "zip" }),
            json!({ "mode": 1 }),
            json!([]),
            json!({ "mode": "APP", "stageDir": s.stage.to_string_lossy(), "version": "1" }),
        ] {
            assert_eq!(err(bad, &s), MALFORMED);
        }
    }

    #[test]
    fn a_version_that_is_not_plain_is_refused() {
        let s = scene("stage-1.1.0", app_stage);
        for version in [
            json!(""),
            json!("../1"),
            json!("-1"),
            json!("1 beta"),
            json!(1),
            json!(null),
            json!("1".repeat(65)),
        ] {
            let mut req = request(&s.stage, "app");
            req["version"] = version;
            assert_eq!(err(req, &s), "The update's version isn't valid.");
        }
        assert!(is_valid_version(&"1".repeat(64)));
        assert!(is_valid_version("0.1.0-alpha.99+build-1"));
    }

    #[test]
    fn a_stage_outside_the_updates_folder_or_not_named_stage_is_refused() {
        let s = scene("stage-1.1.0", app_stage);
        let outside = s.ctx.data_dir.join("elsewhere").join("stage-1.1.0");
        std::fs::create_dir_all(outside.join("resources")).expect("outside");
        std::fs::write(outside.join("resources").join("app.asar"), b"x").expect("asar");
        let refused = "The unpacked update isn't where updates are kept.";
        assert_eq!(err(request(&outside, "app"), &s), refused);
        assert_eq!(
            err(request(&s.ctx.data_dir.join("updates"), "app"), &s),
            refused,
            "the updates folder itself"
        );
        let escaping = s
            .ctx
            .data_dir
            .join("updates")
            .join("..")
            .join("stage-1.1.0");
        assert_eq!(
            err(request(&escaping, "app"), &s),
            refused,
            "a .. that leaves the folder"
        );
        let unnamed = s.ctx.data_dir.join("updates").join("other");
        std::fs::create_dir_all(unnamed.join("resources")).expect("unnamed");
        std::fs::write(unnamed.join("resources").join("app.asar"), b"x").expect("asar");
        assert_eq!(err(request(&unnamed, "app"), &s), refused);
    }

    #[test]
    fn an_incomplete_app_update_is_refused() {
        let s = scene("stage-1.1.0", |dir| {
            std::fs::create_dir_all(dir.join("resources")).expect("resources")
        });
        assert_eq!(
            err(request(&s.stage, "app"), &s),
            "The unpacked update is incomplete."
        );
    }

    #[test]
    fn a_downloaded_file_outside_the_updates_folder_is_refused() {
        let s = scene("stage-1.1.0", app_stage);
        let mut req = request(&s.stage, "app");
        req["files"] = json!([s.ctx.data_dir.join("GodlyPanel.zip").to_string_lossy()]);
        assert_eq!(
            err(req, &s),
            "A downloaded file isn't where updates are kept."
        );
        let mut not_a_string = request(&s.stage, "app");
        not_a_string["files"] = json!([12]);
        assert_eq!(
            err(not_a_string, &s),
            "A downloaded file isn't where updates are kept."
        );
    }

    #[test]
    fn a_missing_files_list_is_the_same_as_an_empty_one() {
        let s = scene("stage-1.1.0", app_stage);
        let mut req = request(&s.stage, "app");
        req.as_object_mut().expect("object").remove("files");
        let plan = validate(&req, &s.ctx).expect("a good request");
        assert_eq!(plan.cleanup, vec![s.stage.clone(), s.ctx.work_dir.clone()]);
    }

    // Windows paths: backslashes are separators only on Windows, where these tests run.
    #[cfg(windows)]
    #[test]
    fn lexical_containment_reads_nothing_from_disk() {
        let base = Path::new("C:\\data\\updates");
        assert!(is_inside(base, Path::new("C:\\data\\updates\\stage-1")));
        assert!(
            !is_inside(base, Path::new("C:\\data\\updates")),
            "the folder itself is not inside"
        );
        assert!(!is_inside(base, Path::new("C:\\data\\other\\stage-1")));
        assert!(!is_inside(
            base,
            Path::new("C:\\data\\updates\\..\\stage-1")
        ));
        assert!(is_inside(
            base,
            Path::new("C:\\data\\updates\\a\\..\\stage-1")
        ));
        assert!(
            !is_inside(base, Path::new("C:\\data\\updates-old\\stage-1")),
            "a sibling with a longer name"
        );
        assert!(
            is_inside(base, Path::new("c:\\DATA\\Updates\\stage-1")),
            "Windows names don't depend on case"
        );
    }
}
