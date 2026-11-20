//! The GodlyPanel desktop shell (ADR-016): a window onto the panel, a tray icon, native dialogs and the login item.
//! Everything that runs the panel (paths, the supervisor, the shell channel, the lock) is in `gp-shell-core`; the update
//! helper is in `gp-update`. This file only connects them to Tauri, the way `electron/main/index.cjs` did for Electron.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gp_shell_core::channel::{FromNode, ToNode};
use gp_shell_core::lock::{self, InstanceLock, LockError};
use gp_shell_core::paths::{self, Env};
use gp_shell_core::stack::{self, Stack, StackConfig, API_LABEL};
use gp_shell_core::supervisor::{
    Event, ProcessSpawner, Supervisor, SupervisorHandle, STOP_TIMEOUT,
};
use gp_shell_core::urlrules;
use serde_json::{json, Value};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::utils::config::Color;
use tauri::{AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

const JOBS_TIMEOUT: Duration = Duration::from_millis(1500);
const MAIN_WINDOW: &str = "main";

/// The page's `window.godlyPanel` (what `electron/preload.cjs` exposed). Only the commands in `capabilities/panel.json` work.
const INIT_SCRIPT: &str = r#"
(() => {
  if (window.top !== window || window.godlyPanel || !window.__TAURI_INTERNALS__) return;
  const invoke = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args);
  const listeners = new Set();
  window.__gpApiState = (state, detail) => {
    for (const cb of [...listeners]) { try { cb(state, detail); } catch (e) { console.error(e); } }
  };
  Object.defineProperty(window, "godlyPanel", {
    enumerable: true,
    value: Object.freeze({
      isDesktopApp: true,
      getInfo: () => invoke("app_info"),
      openDataFolder: () => invoke("open_data_folder"),
      pickFolder: (options) => invoke("pick_folder", { options: options ?? {} }),
      pickFile: (options) => invoke("pick_file", { options: options ?? {} }),
      openFolder: (folder) => invoke("open_folder", { folder }),
      restartApi: () => invoke("restart_api"),
      getApiState: () => invoke("api_state"),
      onApiState: (cb) => { listeners.add(cb); return () => listeners.delete(cb); },
    }),
  });
})();
"#;

/// Tauri reports Windows paths with a `\\?\` prefix; Node cannot use that form, so drop it.
fn plain_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the commands, the tray and the event task share.
struct Shared {
    data_dir: PathBuf,
    portable: bool,
    version: String,
    start_hidden: bool,
    /// Environment the shell was started with (kept for the update request).
    exe_path: PathBuf,
    args: Vec<String>,
    resource_root: PathBuf,
    port: Mutex<u16>,
    handles: Vec<(String, SupervisorHandle)>,
    /// The last thing worth showing next to the state (`{reason, logTail}` after a crash, `{port}` when ready).
    detail: Mutex<Value>,
    quitting: AtomicBool,
    first_ready: AtomicBool,
    tray_state: Mutex<Option<MenuItem<tauri::Wry>>>,
}

impl Shared {
    fn api(&self) -> Option<&SupervisorHandle> {
        self.handles
            .iter()
            .find(|(l, _)| l == API_LABEL)
            .map(|(_, h)| h)
    }

    /// `crashed` if any child gave up, else the API's own state.
    fn overall(&self) -> &'static str {
        if self
            .handles
            .iter()
            .any(|(_, h)| h.state().as_str() == "crashed")
        {
            return "crashed";
        }
        self.api().map_or("stopped", |h| h.state().as_str())
    }

    fn port(&self) -> u16 {
        *lock(&self.port)
    }
}

type Sh<'a> = State<'a, Arc<Shared>>;

// ---------------------------------------------------------------- window, tray, state

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN_WINDOW) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let sh = app.state::<Arc<Shared>>();
    let port = sh.port();
    let Ok(url) = format!("http://127.0.0.1:{port}/").parse() else {
        return;
    };
    let nav_app = app.clone();
    let built = WebviewWindowBuilder::new(app, MAIN_WINDOW, WebviewUrl::External(url))
        .title("GodlyPanel")
        .inner_size(1440.0, 900.0)
        .min_inner_size(900.0, 600.0)
        .background_color(Color(18, 18, 18, 255))
        .data_directory(sh.data_dir.join("webview"))
        .initialization_script(INIT_SCRIPT)
        // Nothing but the panel's own address loads in the window; any other link opens in the real browser.
        .on_navigation(move |target| {
            let port = nav_app.state::<Arc<Shared>>().port();
            if urlrules::is_our_origin(target.as_str(), port) {
                return true;
            }
            if let Some(link) = urlrules::external_link(target.as_str()) {
                let _ = nav_app.opener().open_url(link, None::<&str>);
            }
            false
        })
        .build();
    if let Err(err) = built {
        eprintln!("GodlyPanel: cannot open the window: {err}");
    }
}

fn show_window_on_main(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || show_window(&handle));
}

/// Push the current state to the tray and the page.
fn refresh(app: &AppHandle) {
    let sh = app.state::<Arc<Shared>>();
    let state = sh.overall();
    if let Some(item) = lock(&sh.tray_state).as_ref() {
        let _ = item.set_text(format!("API: {state}"));
    }
    if let Some(w) = app.get_webview_window(MAIN_WINDOW) {
        let detail = lock(&sh.detail).clone();
        let _ = w.eval(format!(
            "window.__gpApiState&&window.__gpApiState({},{})",
            json!(state),
            detail
        ));
    }
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let state = MenuItem::with_id(app, "state", "API: starting", false, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Open GodlyPanel", true, None::<&str>)?;
    let restart = MenuItem::with_id(app, "restart", "Restart API", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &state,
            &PredefinedMenuItem::separator(app)?,
            &open,
            &restart,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    *lock(&app.state::<Arc<Shared>>().tray_state) = Some(state);
    let icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    TrayIconBuilder::with_id("main")
        .icon(icon)
        .tooltip("GodlyPanel")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window_on_main(app),
            "restart" => {
                let sh = app.state::<Arc<Shared>>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(api) = sh.api() {
                        api.restart().await;
                    }
                });
            }
            "quit" => begin_quit(app.clone()),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            let double = matches!(event, TrayIconEvent::DoubleClick { .. });
            let click = matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            );
            if double || click {
                show_window_on_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

// ---------------------------------------------------------------- quitting

/// Stop the children, then leave. Skips the question when `ask` is false (an update is replacing the app).
async fn stop_and_exit(app: AppHandle) {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    sh.quitting.store(true, Ordering::SeqCst);
    // The front end first, so nothing new reaches the API while it stops.
    for (_, handle) in sh.handles.iter().rev() {
        handle.stop(STOP_TIMEOUT).await;
    }
    app.exit(0);
}

/// Quit, after asking when jobs are running ("work in progress" in the Electron app).
fn begin_quit(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let sh = app.state::<Arc<Shared>>().inner().clone();
        if sh.quitting.load(Ordering::SeqCst) {
            return;
        }
        let jobs = match sh.api() {
            Some(api) => api.active_jobs(JOBS_TIMEOUT).await,
            None => Vec::new(),
        };
        if !jobs.is_empty() {
            let list: Vec<String> = jobs.iter().map(|j| format!("• {}", job_name(j))).collect();
            let dialog_app = app.clone();
            let text = format!(
                "{}\n\nQuitting now cancels the install and may leave a partly-downloaded server folder. Already-running game servers are unaffected either way.",
                list.join("\n")
            );
            let count = jobs.len();
            let quit_anyway = tauri::async_runtime::spawn_blocking(move || {
                dialog_app
                    .dialog()
                    .message(text)
                    .title("GodlyPanel — work in progress")
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "Cancel job and quit".into(),
                        "Keep running".into(),
                    ))
                    .blocking_show()
            })
            .await
            .unwrap_or(false);
            if !quit_anyway {
                eprintln!("GodlyPanel: quit cancelled, {count} job(s) running");
                return;
            }
        }
        stop_and_exit(app).await;
    });
}

fn job_name(job: &Value) -> String {
    job.get("label")
        .or_else(|| job.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("a job")
        .to_string()
}

// ---------------------------------------------------------------- messages from the API

fn on_message(app: &AppHandle, message: FromNode) {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    match message {
        FromNode::Ready { port, .. } => {
            let previous = sh.port();
            if let Some(p) = port {
                *lock(&sh.port) = p;
            }
            *lock(&sh.detail) = json!({ "port": sh.port() });
            refresh(app);
            if sh.first_ready.swap(false, Ordering::SeqCst) {
                if !sh.start_hidden {
                    show_window_on_main(app);
                }
            } else if sh.port() != previous {
                // The port was changed in Settings: an open window follows it.
                if let Some(w) = app.get_webview_window(MAIN_WINDOW) {
                    let _ = w.eval(format!(
                        "location.replace({})",
                        json!(format!("http://127.0.0.1:{}/", sh.port()))
                    ));
                }
            }
        }
        FromNode::BindError { code, .. } => {
            let port = sh.port();
            let text = if code.as_deref() == Some("EADDRINUSE") {
                format!("Port {port} is already in use — another program (or a second copy of GodlyPanel) has it.")
            } else {
                format!(
                    "Could not start the web server ({}).",
                    code.as_deref().unwrap_or("unknown error")
                )
            };
            app.dialog()
                .message(text)
                .title("GodlyPanel — cannot start")
                .kind(MessageDialogKind::Error)
                .show(|_| {});
        }
        FromNode::StartupSettings {
            open_at_login,
            start_hidden,
        } => {
            apply_login_item(&sh, open_at_login, start_hidden);
        }
        FromNode::Notify { title, body } => {
            let title: String = title
                .unwrap_or_else(|| "GodlyPanel".into())
                .chars()
                .take(100)
                .collect();
            let body: String = body.unwrap_or_default().chars().take(400).collect();
            if let Err(err) = app.notification().builder().title(title).body(body).show() {
                eprintln!("GodlyPanel: cannot show a notification: {err}");
            }
        }
        FromNode::ApplyUpdate {
            mode,
            stage_dir,
            version,
            files,
        } => {
            let request =
                json!({ "mode": mode, "stageDir": stage_dir, "version": version, "files": files });
            let app = app.clone();
            tauri::async_runtime::spawn(async move { handle_apply_update(app, request).await });
        }
        FromNode::ActiveJobs { .. } => {}
    }
}

/// "Start when I sign in". Only a packaged build registers itself, so a dev run never leaves an entry that points at `target/`.
fn apply_login_item(sh: &Shared, open_at_login: bool, hidden: bool) {
    if cfg!(debug_assertions) {
        return;
    }
    let mut args: Vec<String> = sh
        .args
        .iter()
        .filter(|a| a.starts_with("--data-dir="))
        .cloned()
        .collect();
    if hidden {
        args.push("--hidden".into());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("GodlyPanel")
        .set_app_path(&sh.exe_path.to_string_lossy())
        .set_args(&arg_refs)
        .build()
        .and_then(|login| {
            if open_at_login {
                login.enable()
            } else {
                login.disable()
            }
        });
    if let Err(err) = result {
        // Turning it off when it was never on is not worth a message.
        if open_at_login {
            eprintln!("GodlyPanel: cannot change the start-at-sign-in setting: {err}");
        }
    }
}

async fn handle_apply_update(app: AppHandle, request: Value) {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let refuse = |reason: String| {
        let sh = sh.clone();
        async move {
            if let Some(api) = sh.api() {
                api.send(ToNode::UpdateRefused { reason }).await;
            }
        }
    };
    let jobs = match sh.api() {
        Some(api) => api.active_jobs(JOBS_TIMEOUT).await,
        None => Vec::new(),
    };
    if !jobs.is_empty() {
        let names: Vec<String> = jobs.iter().map(job_name).collect();
        return refuse(format!(
            "{} still running. Wait for it to finish, then update.",
            names.join(", ")
        ))
        .await;
    }
    if let Err(reason) = launch_update(&sh, &request) {
        return refuse(reason).await;
    }
    stop_and_exit(app).await;
}

/// Check the request and start `gp-apply-update` from a temporary copy (the app folder is about to be replaced).
fn launch_update(sh: &Shared, request: &Value) -> Result<(), String> {
    let helper_name = if cfg!(windows) {
        "gp-apply-update.exe"
    } else {
        "gp-apply-update"
    };
    let helper = sh.resource_root.join("bin").join(helper_name);
    if !helper.exists() {
        return Err("The update helper is missing from the app.".into());
    }
    let work = tempdir("gp-update-").map_err(|e| format!("Cannot prepare the update: {e}"))?;
    let ctx = gp_update::request::Context {
        data_dir: sh.data_dir.clone(),
        exe_path: sh.exe_path.clone(),
        current_version: sh.version.clone(),
        argv: sh.args.clone(),
        pid: std::process::id(),
        work_dir: work.clone(),
    };
    let plan = match gp_update::request::validate(request, &ctx) {
        Ok(plan) => plan,
        Err(reason) => {
            let _ = fs::remove_dir_all(&work);
            return Err(reason);
        }
    };
    let run_helper = work.join(helper_name);
    let plan_file = work.join("plan.json");
    let staged = fs::copy(&helper, &run_helper)
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::to_vec(&plan).map_err(|e| e.to_string()))
        .and_then(|bytes| fs::write(&plan_file, bytes).map_err(|e| e.to_string()));
    if let Err(err) = staged {
        let _ = fs::remove_dir_all(&work);
        return Err(format!("Cannot prepare the update: {err}"));
    }
    note_update(
        &plan.log_file,
        &format!(
            "Handed over to the update helper for {} -> {}.",
            sh.version, plan.version
        ),
    );
    if let Err(err) = spawn_detached(&run_helper, &plan_file, &work) {
        let _ = fs::remove_dir_all(&work);
        return Err(format!("The update helper couldn't be started ({err})."));
    }
    Ok(())
}

fn note_update(log: &Path, text: &str) {
    use std::io::Write;
    if let Some(dir) = log.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "[app] {text}");
    }
}

/// The helper must outlive this process.
fn spawn_detached(program: &Path, plan: &Path, cwd: &Path) -> std::io::Result<()> {
    let mut cmd = Command::new(program);
    cmd.arg(plan).current_dir(cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_| ())
}

fn tempdir(prefix: &str) -> std::io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = base.join(format!("{prefix}{}-{nanos:x}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// A finished update leaves its temporary copy behind on Windows (a running exe cannot delete itself); clear old ones.
fn sweep_update_leftovers() {
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("gp-update-") {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(3600));
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

// ---------------------------------------------------------------- crash dialog

fn on_crash(app: &AppHandle, label: String, reason: String, log_tail: String) {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    *lock(&sh.detail) = json!({ "reason": reason, "logTail": log_tail });
    refresh(app);
    let tail: String = {
        let chars: Vec<char> = log_tail.chars().collect();
        chars[chars.len().saturating_sub(2000)..].iter().collect()
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let dialog_app = app.clone();
        let choice = tauri::async_runtime::spawn_blocking(move || {
            dialog_app
                .dialog()
                .message(format!("{reason}\n\nRecent log output:\n\n{tail}"))
                .title("GodlyPanel — API stopped")
                .kind(MessageDialogKind::Error)
                .buttons(MessageDialogButtons::YesNoCancelCustom(
                    "Retry".into(),
                    "Open log folder".into(),
                    "Quit".into(),
                ))
                .blocking_show_with_result()
        })
        .await;
        let sh = app.state::<Arc<Shared>>().inner().clone();
        let picked = match choice {
            Ok(tauri_plugin_dialog::MessageDialogResult::Custom(name)) => name,
            Ok(tauri_plugin_dialog::MessageDialogResult::Yes) => "Retry".into(),
            Ok(tauri_plugin_dialog::MessageDialogResult::No) => "Open log folder".into(),
            _ => "Quit".into(),
        };
        match picked.as_str() {
            "Retry" => {
                if let Some((_, handle)) = sh.handles.iter().find(|(l, _)| *l == label) {
                    handle.restart().await;
                }
            }
            "Open log folder" => {
                let _ = app
                    .opener()
                    .open_path(sh.data_dir.join("logs").to_string_lossy(), None::<&str>);
            }
            _ => stop_and_exit(app).await,
        }
    });
}

// ---------------------------------------------------------------- commands (window.godlyPanel)

#[tauri::command]
fn app_info(sh: Sh<'_>) -> Value {
    json!({
        "version": sh.version,
        "dataDir": sh.data_dir,
        "portable": sh.portable,
        "port": sh.port(),
        "apiState": sh.overall(),
    })
}

#[tauri::command]
fn open_data_folder(app: AppHandle, sh: Sh<'_>) -> String {
    match app
        .opener()
        .open_path(sh.data_dir.to_string_lossy(), None::<&str>)
    {
        Ok(()) => String::new(),
        Err(err) => err.to_string(),
    }
}

#[tauri::command]
async fn pick_folder(app: AppHandle, options: Option<Value>) -> Option<String> {
    let options = options.unwrap_or(Value::Null);
    let mut dialog = app
        .dialog()
        .file()
        .set_title(options["title"].as_str().unwrap_or("Choose a folder"));
    if let Some(dir) = options["defaultPath"].as_str().filter(|d| !d.is_empty()) {
        dialog = dialog.set_directory(dir);
    }
    dialog
        .blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
async fn pick_file(app: AppHandle, options: Option<Value>) -> Option<String> {
    let options = options.unwrap_or(Value::Null);
    let mut dialog = app
        .dialog()
        .file()
        .set_title(options["title"].as_str().unwrap_or("Choose a file"));
    if let Some(filters) = options["filters"].as_array() {
        for filter in filters {
            let name = filter["name"].as_str().unwrap_or("Files");
            let extensions: Vec<&str> = filter["extensions"]
                .as_array()
                .map(|list| list.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            dialog = dialog.add_filter(name, &extensions);
        }
    }
    dialog
        .blocking_pick_file()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

/// Opens a folder in the file manager. Only folders: asking to open a file would run it.
#[tauri::command]
fn open_folder(app: AppHandle, folder: Option<String>) -> String {
    let Some(folder) = folder else {
        return "Not a folder.".into();
    };
    match fs::metadata(&folder) {
        Ok(meta) if meta.is_dir() => match app.opener().open_path(folder, None::<&str>) {
            Ok(()) => String::new(),
            Err(err) => err.to_string(),
        },
        Ok(_) => "Not a folder.".into(),
        Err(_) => "That folder doesn't exist.".into(),
    }
}

#[tauri::command]
async fn restart_api(sh: Sh<'_>) -> Result<(), String> {
    let handles: Vec<SupervisorHandle> = sh.handles.iter().map(|(_, h)| h.clone()).collect();
    for handle in handles {
        handle.restart().await;
    }
    Ok(())
}

#[tauri::command]
fn api_state(sh: Sh<'_>) -> &'static str {
    sh.overall()
}

// ---------------------------------------------------------------- start up

#[derive(Default)]
struct Flags {
    stack: Option<Stack>,
    hidden: bool,
}

fn parse_flags(args: &[String]) -> Flags {
    let mut flags = Flags::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--hidden" {
            flags.hidden = true;
        } else if let Some(value) = arg.strip_prefix("--stack=") {
            flags.stack = value.parse().ok();
        } else if arg == "--stack" {
            flags.stack = iter.next().and_then(|v| v.parse().ok());
        }
    }
    flags
}

fn fatal(message: &str) -> ! {
    eprintln!("GodlyPanel: {message}");
    std::process::exit(1)
}

fn main() {
    let mut env = Env::from_process();
    let flags = parse_flags(&env.args);
    let stack = flags
        .stack
        .or_else(|| env.var("GHP_STACK").and_then(|s| s.parse().ok()))
        .unwrap_or(Stack::Node);

    let data = paths::resolve_data_dir(&env);
    if let Err(err) = fs::create_dir_all(&data.dir) {
        fatal(&format!("cannot create {}: {err}", data.dir.display()));
    }
    // One copy per data folder: a second start asks the first to show its window and leaves.
    let instance = match InstanceLock::acquire(&data.dir) {
        Ok(lock) => lock,
        Err(LockError::Held { .. }) => {
            let _ = lock::request_show(&data.dir);
            return;
        }
        Err(LockError::Io(err)) => fatal(&format!("cannot take the instance lock: {err}")),
    };

    let version = env!("CARGO_PKG_VERSION").to_string();
    let secrets = paths::resolve_secrets_dir(&env, &data);
    let port = stack::read_configured_port(&data.dir);
    let args = env.args.clone();
    let exe_path = env.exe_path.clone();
    let fell_back = data.fell_back;
    let data_dir = data.dir.clone();
    let portable = data.portable;
    env.service = false;

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_deep_link::init())
        .invoke_handler(tauri::generate_handler![
            app_info,
            open_data_folder,
            pick_folder,
            pick_file,
            open_folder,
            restart_api,
            api_state
        ])
        .setup(move |app| {
            let resource_root = match env.var("GHP_RESOURCE_ROOT") {
                Some(root) => PathBuf::from(root),
                None => plain_path(app.path().resource_dir().unwrap_or_else(|_| paths::resolve_resource_root(&env))),
            };
            let exe = |dir: &str, name: &str| {
                resource_root.join(dir).join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() })
            };
            let cfg = StackConfig {
                data_dir: data_dir.clone(),
                resource_root: resource_root.clone(),
                secrets_dir: secrets.clone(),
                port,
                app_version: version.clone(),
                self_update: !cfg!(debug_assertions),
                app_dir: exe_path.parent().map(Path::to_path_buf).unwrap_or_default(),
                app_exe: exe_path.clone(),
                node: env.var("GHP_NODE").map(PathBuf::from).unwrap_or_else(|| exe("node", "node")),
                server_entry: env
                    .var("GHP_SERVER_ENTRY")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| resource_root.join("app").join("src").join("server").join("index.js")),
                godlyd: env.var("GHP_GODLYD").map(PathBuf::from).unwrap_or_else(|| exe("bin", "godlyd")),
            };
            let specs = stack::build_specs(stack, &cfg).map_err(|e| e.to_string())?;

            let logs = data_dir.join("logs");
            let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            let mut handles: Vec<(String, SupervisorHandle)> = Vec::new();
            let mut supervisors = Vec::new();
            for spec in specs {
                let label = spec.label.clone();
                let (supervisor, handle) = Supervisor::new(ProcessSpawner, spec, &logs, events_tx.clone())
                    .map_err(|e| format!("cannot open the log for {label}: {e}"))?;
                supervisors.push(supervisor);
                handles.push((label, handle));
            }
            drop(events_tx);

            let shared = Arc::new(Shared {
                data_dir: data_dir.clone(),
                portable,
                version: version.clone(),
                start_hidden: flags.hidden,
                exe_path: exe_path.clone(),
                args: args.clone(),
                resource_root,
                port: Mutex::new(port),
                handles: handles.clone(),
                detail: Mutex::new(Value::Null),
                quitting: AtomicBool::new(false),
                first_ready: AtomicBool::new(true),
                tray_state: Mutex::new(None),
            });
            app.manage(shared.clone());
            build_tray(app.handle())?;
            sweep_update_leftovers();
            let _ = tauri_plugin_deep_link::DeepLinkExt::deep_link(app).register("godlypanel");

            for supervisor in supervisors {
                tauri::async_runtime::spawn(supervisor.run());
            }
            for (_, handle) in &handles {
                let mut changes = handle.subscribe();
                let app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    while changes.changed().await.is_ok() {
                        refresh(&app);
                    }
                });
            }
            let events_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while let Some(event) = events.recv().await {
                    match event {
                        Event::Message(message) => on_message(&events_app, message),
                        Event::Crashed { label, reason, log_tail, .. } => on_crash(&events_app, label, reason, log_tail),
                    }
                }
            });

            // A second start of the app drops a marker file; show the window when it appears.
            let show_dir = data_dir.clone();
            let show_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if lock::take_show_request(&show_dir) {
                        show_window_on_main(&show_app);
                    }
                }
            });

            if fell_back {
                app.dialog()
                    .message(format!(
                        "Could not write next to the application, so app data is stored in your user profile instead.\n\n{}",
                        data_dir.display()
                    ))
                    .title("GodlyPanel — data location")
                    .kind(MessageDialogKind::Info)
                    .show(|_| {});
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|err| fatal(&format!("cannot start the shell: {err}")));

    app.run(move |app, event| {
        // Closing the window keeps the panel running in the tray; only the Quit item (or an update) leaves.
        if let RunEvent::ExitRequested { api, code, .. } = &event {
            let quitting = app
                .try_state::<Arc<Shared>>()
                .is_some_and(|sh| sh.quitting.load(Ordering::SeqCst));
            if code.is_none() && !quitting {
                api.prevent_exit();
            }
        }
        let _ = &instance;
    });
}
