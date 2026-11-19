//! What the backup service needs from the rest of the panel: the server's gate and RCON, the activity feed, the disk,
//! the settle pause, and the plain data it reads about a server. Callers wire the real ones; tests use [`fakes`].

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use serde_json::Value;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A server as the backup code sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerView {
    pub name: String,
    pub install_dir: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    pub start_script: Option<PathBuf>,
    /// The template type (the key of the built-in list), when the server has one.
    pub template_type: Option<String>,
    /// The pack's `[[backup]]` blocks, when its game is a pack.
    pub pack_backup: Option<PackBackup>,
}

/// A pack's backup blocks, with the layout root they are relative to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackBackup {
    pub layout_root: String,
    pub blocks: Vec<PackBlock>,
}

/// One `[[backup]]` block: a `path` or a `from_property`, with its label and excludes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackBlock {
    pub path: Option<String>,
    pub from_property: Option<FromProperty>,
    pub label: String,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromProperty {
    pub file: String,
    pub key: String,
    pub default: String,
    pub suffix: Option<String>,
}

/// The RCON save commands of a game (`getSaveCommand`, `getSavePauseCommands`) and whether RCON is set up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavePlan {
    pub save_command: Option<String>,
    /// `(off, on)` for games that need the world writes stopped during a copy (Minecraft: `save-off`, `save-on`).
    pub pause: Option<(String, String)>,
    pub rcon: bool,
}

impl SavePlan {
    /// A live backup can save on command: the game has a save command and RCON is set up.
    pub fn can_save_on_command(&self) -> bool {
        self.save_command.is_some() && self.rcon
    }
}

/// Starts and stops a server's own program. The real one uses the process engine's grace periods.
pub trait ServerGate: Send + Sync {
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool>;
    /// True once a stopped server has finished shutting down.
    fn is_fully_stopped<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool>;
    fn stop_and_wait<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Starts the server and waits for it to answer. `Ok(false)` when it did not answer in time.
    fn start_and_wait<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, String>>;
}

/// Save commands over RCON.
pub trait RconSaver: Send + Sync {
    fn save_plan<'a>(&'a self, name: &'a str) -> BoxFuture<'a, SavePlan>;
    fn send<'a>(&'a self, name: &'a str, command: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// The activity feed and the live progress stream.
pub trait EventSink: Send + Sync {
    /// One activity entry: `kind` is the event name (`backup.completed`), `level` is `info`, `warn` or `error`.
    fn event(&self, kind: &str, level: &str, server: &str, message: &str, data: Option<Value>);
    /// A progress phase (`checking`, `stopping`, `saving`, `copying`, `verifying`, `starting`, `done`).
    fn progress(&self, server: &str, phase: &str, detail: Option<&str>);
}

/// Free space on the drive of a folder. Implementations create the folder first, as `freeBytes` does.
pub trait Disk: Send + Sync {
    fn free_bytes(&self, dir: &Path) -> Result<u64, String>;
}

/// The pause after a save command, so the game has written its files (5 s in production).
pub trait Settle: Send + Sync {
    fn settle(&self) -> BoxFuture<'_, ()>;
}

/// The real settle: sleeps for a fixed time.
pub struct SleepSettle(pub Duration);

impl Settle for SleepSettle {
    fn settle(&self) -> BoxFuture<'_, ()> {
        let duration = self.0;
        Box::pin(async move { tokio::time::sleep(duration).await })
    }
}

/// The panel-wide settings and each server's own options.
pub trait ConfigView: Send + Sync {
    fn panel(&self) -> crate::settings::PanelBackupConfig;
    fn server_options(&self, server: &str) -> crate::settings::ServerBackupOptions;
}

#[cfg(any(test, feature = "testing"))]
pub mod fakes {
    //! Fakes of every port, recording what was asked. They are what the service's tests run against, and other
    //! crates can use them with the `testing` feature.

    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Mutex;

    use super::*;

    /// A server gate that keeps its state in memory and records each call.
    #[derive(Default)]
    pub struct FakeGate {
        pub running: Mutex<bool>,
        pub start_answers: Mutex<bool>,
        pub calls: Mutex<Vec<String>>,
        pub fail_stop: Mutex<bool>,
    }

    impl FakeGate {
        pub fn new(running: bool) -> Self {
            Self {
                running: Mutex::new(running),
                start_answers: Mutex::new(true),
                ..Self::default()
            }
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    impl ServerGate for FakeGate {
        fn is_running<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
            Box::pin(async move { self.running.lock().map(|r| *r).unwrap_or(false) })
        }

        fn is_fully_stopped<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
            Box::pin(async move { !self.running.lock().map(|r| *r).unwrap_or(false) })
        }

        fn stop_and_wait<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.calls.lock().map(|mut c| c.push("stop".into())).ok();
                if self.fail_stop.lock().map(|f| *f).unwrap_or(false) {
                    return Err("the process would not exit".into());
                }
                if let Ok(mut running) = self.running.lock() {
                    *running = false;
                }
                Ok(())
            })
        }

        fn start_and_wait<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            Box::pin(async move {
                self.calls.lock().map(|mut c| c.push("start".into())).ok();
                if let Ok(mut running) = self.running.lock() {
                    *running = true;
                }
                Ok(self.start_answers.lock().map(|a| *a).unwrap_or(false))
            })
        }
    }

    /// RCON that records each command. A command listed in `fail` returns an error.
    #[derive(Default)]
    pub struct FakeRcon {
        pub plan: SavePlan,
        pub sent: Mutex<Vec<String>>,
        pub fail: Vec<String>,
    }

    impl RconSaver for FakeRcon {
        fn save_plan<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, SavePlan> {
            let plan = self.plan.clone();
            Box::pin(async move { plan })
        }

        fn send<'a>(
            &'a self,
            _name: &'a str,
            command: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.sent
                    .lock()
                    .map(|mut s| s.push(command.to_string()))
                    .ok();
                if self.fail.iter().any(|f| f == command) {
                    Err(format!("{command} failed"))
                } else {
                    Ok(())
                }
            })
        }
    }

    /// Records every activity entry and progress phase.
    #[derive(Default)]
    pub struct FakeEvents {
        pub events: Mutex<Vec<(String, String, String)>>,
        pub phases: Mutex<Vec<String>>,
    }

    impl FakeEvents {
        pub fn kinds(&self) -> Vec<String> {
            self.events
                .lock()
                .map(|e| e.iter().map(|(kind, _, _)| kind.clone()).collect())
                .unwrap_or_default()
        }

        pub fn messages(&self, kind: &str) -> Vec<String> {
            self.events
                .lock()
                .map(|e| {
                    e.iter()
                        .filter(|(k, _, _)| k == kind)
                        .map(|(_, _, m)| m.clone())
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    impl EventSink for FakeEvents {
        fn event(
            &self,
            kind: &str,
            level: &str,
            _server: &str,
            message: &str,
            _data: Option<Value>,
        ) {
            if let Ok(mut events) = self.events.lock() {
                events.push((kind.into(), level.into(), message.into()));
            }
        }

        fn progress(&self, _server: &str, phase: &str, _detail: Option<&str>) {
            if let Ok(mut phases) = self.phases.lock() {
                phases.push(phase.into());
            }
        }
    }

    /// A disk with a fixed amount free.
    pub struct FakeDisk(pub u64);

    impl Disk for FakeDisk {
        fn free_bytes(&self, _dir: &Path) -> Result<u64, String> {
            Ok(self.0)
        }
    }

    /// Settles at once and counts the calls.
    #[derive(Default)]
    pub struct FakeSettle(pub Mutex<u32>);

    impl Settle for FakeSettle {
        fn settle(&self) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                if let Ok(mut count) = self.0.lock() {
                    *count += 1;
                }
            })
        }
    }

    /// Panel config and per-server options held in memory.
    #[derive(Default)]
    pub struct FakeConfig {
        pub panel: crate::settings::PanelBackupConfig,
        pub servers: HashMap<String, crate::settings::ServerBackupOptions>,
    }

    impl ConfigView for FakeConfig {
        fn panel(&self) -> crate::settings::PanelBackupConfig {
            self.panel.clone()
        }

        fn server_options(&self, server: &str) -> crate::settings::ServerBackupOptions {
            self.servers.get(server).cloned().unwrap_or_default()
        }
    }
}
