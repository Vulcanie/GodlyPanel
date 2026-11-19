//! Runs due tasks. Port of the run half of `scheduler.js`: a tick every 15 s
//! decides what is due, each server of a task runs in parallel, results are
//! joined and saved, and events are sent to a sink.
//!
//! The traits are synchronous. The production executor blocks, so the glue runs
//! `tick` and `run_task` on blocking threads.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};

use crate::schedule::{decide, iso_from_ms, utf16_prefix, Kind, Task, Verdict, Zone};
use crate::store::{is_once, next_run_at, SchedulerStore};
use crate::Error;

/// A task that was due this long ago is skipped, not run late.
pub const CATCH_UP_MS: i64 = 30 * 60_000;
const MAX_SUMMARY_UNITS: usize = 500;

/// Time as the scheduler sees it. `sleep_ms` is what the countdown waits with, so
/// a test clock can advance instead of waiting.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn sleep_ms(&self, ms: u64);
}

/// The machine's clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }

    fn sleep_ms(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Failed,
    /// Nothing was done, for a reason worth saying (the server was down).
    Skipped,
}

/// What an executor did for one server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub status: Status,
    pub message: String,
}

impl Outcome {
    pub fn ok(message: impl Into<String>) -> Outcome {
        Outcome {
            status: Status::Ok,
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Outcome {
        Outcome {
            status: Status::Failed,
            message: message.into(),
        }
    }

    pub fn skipped(message: impl Into<String>) -> Outcome {
        Outcome {
            status: Status::Skipped,
            message: message.into(),
        }
    }
}

/// The work a task does on a server. The runner has already checked that the
/// server exists and is running (or has a game update, for `update`) before it
/// calls these. The messages from `backup`, `announce` and `command` are used as
/// they are. For `restart` and `update` the runner writes `restarted` and
/// `updated` on success.
pub trait Executor: Send + Sync {
    fn server_names(&self) -> Vec<String>;
    fn is_running(&self, server: &str) -> bool;
    fn has_update(&self, server: &str) -> bool;
    /// Sends one countdown line to the players. A failure is only logged.
    fn warn_players(&self, server: &str, text: &str);
    fn backup(&self, server: &str, task: &Task) -> Outcome;
    fn restart(&self, server: &str) -> Outcome;
    fn update(&self, server: &str) -> Outcome;
    fn announce(&self, server: &str, message: &str) -> Outcome;
    fn command(&self, server: &str, command: &str) -> Outcome;
}

/// One event for the activity feed.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub event_type: &'static str,
    pub level: &'static str,
    pub server: Option<String>,
    pub message: String,
    pub data: Option<Value>,
}

pub trait EventSink: Send + Sync {
    fn emit(&self, event: Event);
}

/// One server's result within a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ServerResult {
    pub server: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunOutcome {
    NotFound,
    /// The task is already running; the new request was refused.
    AlreadyRunning,
    Finished {
        ok: bool,
        results: Vec<ServerResult>,
    },
}

/// A task as the API lists it: the stored task plus its next run and whether it
/// is running now.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskView {
    pub task: Task,
    pub next_run_at: Option<String>,
    pub running: bool,
}

impl TaskView {
    /// Node's shape: the task's keys, then `nextRunAt` and `running`.
    pub fn to_value(&self) -> Value {
        let mut map = match serde_json::to_value(&self.task) {
            Ok(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        map.insert(
            "nextRunAt".to_string(),
            self.next_run_at.clone().map_or(Value::Null, Value::String),
        );
        map.insert("running".to_string(), Value::Bool(self.running));
        Value::Object(map)
    }
}

struct State {
    store: SchedulerStore,
    running: HashSet<String>,
}

/// A server's result plus whether an announcement actually went out, which
/// decides whether the rotation moves on.
struct Ran {
    result: ServerResult,
    sent: bool,
}

pub struct Scheduler<C: Clock, E: Executor> {
    clock: C,
    exec: E,
    zone: Arc<dyn Zone>,
    sink: Arc<dyn EventSink>,
    state: Mutex<State>,
}

impl<C: Clock, E: Executor> Scheduler<C, E> {
    /// Loads the schedules file at `path`.
    pub fn open(
        path: PathBuf,
        clock: C,
        zone: Arc<dyn Zone>,
        exec: E,
        sink: Arc<dyn EventSink>,
    ) -> Scheduler<C, E> {
        Scheduler {
            clock,
            exec,
            zone,
            sink,
            state: Mutex::new(State {
                store: SchedulerStore::open(path),
                running: HashSet::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn list(&self) -> Vec<TaskView> {
        let state = self.lock();
        state
            .store
            .tasks()
            .iter()
            .map(|task| TaskView {
                next_run_at: next_run_at(task, self.zone.as_ref()),
                running: state.running.contains(&task.id),
                task: task.clone(),
            })
            .collect()
    }

    /// Adds a task with a new random id, created now.
    pub fn add(&self, input: &Value) -> Result<TaskView, Error> {
        let known = self.exec.server_names();
        let now = self.clock.now_ms();
        let id = uuid::Uuid::new_v4().to_string();
        let mut state = self.lock();
        let task = state
            .store
            .add(input, &known, now, id, self.zone.as_ref())?;
        Ok(self.view(&state, task))
    }

    /// Merges and validates an update. `None` when the id is unknown.
    pub fn update(&self, id: &str, input: &Value) -> Result<Option<TaskView>, Error> {
        let known = self.exec.server_names();
        let now = self.clock.now_ms();
        let mut state = self.lock();
        let updated = state
            .store
            .update(id, input, now, &known, self.zone.as_ref())?;
        Ok(updated.map(|task| self.view(&state, task)))
    }

    pub fn remove(&self, id: &str) -> Result<bool, Error> {
        self.lock().store.remove(id)
    }

    /// Takes a deleted server out of every schedule.
    pub fn forget_server(&self, name: &str) -> Result<(), Error> {
        self.lock().store.forget_server(name)
    }

    fn view(&self, state: &State, task: Task) -> TaskView {
        TaskView {
            next_run_at: next_run_at(&task, self.zone.as_ref()),
            running: state.running.contains(&task.id),
            task,
        }
    }

    /// Runs a task now on all its servers. Each server runs on its own thread, so
    /// a slow one does not hold the others back. The task is marked running for
    /// the whole time.
    pub fn run_task(&self, id: &str, manual: bool) -> Result<RunOutcome, Error> {
        let task = {
            let mut state = self.lock();
            let Some(task) = state.store.get(id).cloned() else {
                return Ok(RunOutcome::NotFound);
            };
            if state.running.contains(id) {
                return Ok(RunOutcome::AlreadyRunning);
            }
            state.running.insert(id.to_string());
            task
        };

        let ran = self.execute(&task);
        let finished_at = self.clock.now_ms();
        let ok = ran.iter().all(|r| r.result.ok);
        let results: Vec<ServerResult> = ran.iter().map(|r| r.result.clone()).collect();
        let summary = results
            .iter()
            .map(|r| format!("{}: {}", r.server, r.message))
            .collect::<Vec<_>>()
            .join("; ");
        let status = if ok { "ok" } else { "failed" };

        // The rotation moves on once for the announcement that went out.
        let next_message = match task.options.messages.as_deref() {
            Some(messages)
                if task.kind == Kind::Announce
                    && !messages.is_empty()
                    && ran.iter().any(|r| r.sent) =>
            {
                let at = task.next_message.unwrap_or(0) as usize % messages.len();
                Some(((at + 1) % messages.len()) as u32)
            }
            _ => None,
        };

        let last_run = iso_from_ms(finished_at).unwrap_or_default();
        let summary_text = utf16_prefix(&summary, MAX_SUMMARY_UNITS);
        let mut state = self.lock();
        state.running.remove(id);
        state.store.update_in_place(id, |t| {
            t.last_run_at = Some(last_run);
            t.last_status = Some(status.to_string());
            t.last_message = Some(summary_text);
            if let Some(next) = next_message {
                t.next_message = Some(next);
            }
            if is_once(t) {
                t.enabled = false;
            }
        });
        state.store.persist()?;
        drop(state);

        let label = if task.name.is_empty() {
            format!("{} schedule", task.kind.as_str())
        } else {
            task.name.clone()
        };
        let verb = if manual { "Ran" } else { "Scheduled" };
        let outcome_word = if ok { "finished" } else { "had a problem" };
        self.sink.emit(Event {
            event_type: if ok {
                "schedule.ran"
            } else {
                "schedule.failed"
            },
            level: if ok { "info" } else { "error" },
            server: if task.servers.len() == 1 {
                task.servers.first().cloned()
            } else {
                None
            },
            message: format!("{verb}: {label} {outcome_word}. {summary}"),
            data: Some(json!({ "taskId": id, "kind": task.kind.as_str() })),
        });
        Ok(RunOutcome::Finished { ok, results })
    }

    /// Runs the task on every server in parallel. A panic in one server is a
    /// failure for that server only.
    fn execute(&self, task: &Task) -> Vec<Ran> {
        thread::scope(|scope| {
            let handles: Vec<_> = task
                .servers
                .iter()
                .map(|server| scope.spawn(move || self.run_on_server(task, server)))
                .collect();
            task.servers
                .iter()
                .zip(handles)
                .map(|(server, handle)| {
                    handle.join().unwrap_or_else(|_| Ran {
                        result: ServerResult {
                            server: server.clone(),
                            ok: false,
                            message: "the task failed unexpectedly".to_string(),
                        },
                        sent: false,
                    })
                })
                .collect()
        })
    }

    fn run_on_server(&self, task: &Task, server: &str) -> Ran {
        let done = |ok: bool, message: String| Ran {
            result: ServerResult {
                server: server.to_string(),
                ok,
                message,
            },
            sent: false,
        };
        // A stopped server is "ok" with a note, as Node reports it.
        if !self.exec.server_names().iter().any(|name| name == server) {
            return done(false, "the server no longer exists".to_string());
        }
        match task.kind {
            Kind::Backup => {
                let out = self.exec.backup(server, task);
                done(out.status != Status::Failed, out.message)
            }
            Kind::Restart => {
                if !self.exec.is_running(server) {
                    return done(true, "wasn't running, so left alone".to_string());
                }
                let warn = task.options.warn_minutes.clone().unwrap_or_default();
                run_countdown(&self.exec, &self.clock, server, &warn, "restarting");
                let out = self.exec.restart(server);
                if out.status == Status::Ok {
                    self.sink.emit(Event {
                        event_type: "server.restarted.scheduled",
                        level: "info",
                        server: Some(server.to_string()),
                        message: format!("{server} was restarted on schedule."),
                        data: None,
                    });
                    return done(true, "restarted".to_string());
                }
                done(out.status != Status::Failed, out.message)
            }
            Kind::Update => {
                if !self.exec.has_update(server) {
                    return done(true, "has no game update to run".to_string());
                }
                let warn = task.options.warn_minutes.clone().unwrap_or_default();
                run_countdown(
                    &self.exec,
                    &self.clock,
                    server,
                    &warn,
                    "updating and restarting",
                );
                let out = self.exec.update(server);
                if out.status == Status::Ok {
                    return done(true, "updated".to_string());
                }
                done(out.status != Status::Failed, out.message)
            }
            Kind::Announce => {
                if !self.exec.is_running(server) {
                    return done(true, "wasn't running, so nothing was announced".to_string());
                }
                let messages = task.options.messages.as_deref().unwrap_or(&[]);
                if messages.is_empty() {
                    return done(false, "there is no message to say".to_string());
                }
                let at = task.next_message.unwrap_or(0) as usize % messages.len();
                let out = self.exec.announce(server, &messages[at]);
                let sent = out.status == Status::Ok;
                Ran {
                    result: ServerResult {
                        server: server.to_string(),
                        ok: out.status != Status::Failed,
                        message: out.message,
                    },
                    sent,
                }
            }
            Kind::Command => {
                if !self.exec.is_running(server) {
                    return done(
                        true,
                        "wasn't running, so the command wasn't sent".to_string(),
                    );
                }
                let command = task.options.command.as_deref().unwrap_or("");
                let out = self.exec.command(server, command);
                done(out.status != Status::Failed, out.message)
            }
        }
    }

    /// Called every 15 s. Skips what is long overdue, starts what is due on its own
    /// threads, and leaves the rest. Returns the started runs' handles.
    pub fn tick(self: Arc<Self>, now: i64) -> Vec<JoinHandle<()>>
    where
        C: 'static,
        E: 'static,
    {
        let snapshot: Vec<Task> = self.lock().store.tasks().to_vec();
        let mut handles = Vec::new();
        for task in snapshot {
            if !task.enabled || self.lock().running.contains(&task.id) {
                continue;
            }
            match decide(&task, now, CATCH_UP_MS, self.zone.as_ref()) {
                Verdict::Wait => {}
                Verdict::Skip => {
                    // A save error here is retried on the next tick's write; nothing else depends on it.
                    let _ = self.skip(&task, now);
                }
                Verdict::Run => {
                    let me = Arc::clone(&self);
                    let id = task.id.clone();
                    handles.push(thread::spawn(move || {
                        let _ = me.run_task(&id, false);
                    }));
                }
            }
        }
        handles
    }

    /// A task that was due long ago is recorded as skipped and does not run. Its
    /// next run counts from now, so there is no backlog.
    fn skip(&self, task: &Task, now: i64) -> Result<(), Error> {
        let at = iso_from_ms(now).unwrap_or_default();
        let mut state = self.lock();
        state.store.update_in_place(&task.id, |t| {
            t.last_run_at = Some(at);
            t.last_status = Some("skipped".to_string());
            t.last_message =
                Some("It was due while the panel wasn't running, so it was skipped.".to_string());
            if is_once(t) {
                t.enabled = false;
            }
        });
        state.store.persist()?;
        drop(state);
        let label = if task.name.is_empty() {
            task.kind.as_str()
        } else {
            task.name.as_str()
        };
        self.sink.emit(Event {
            event_type: "schedule.skipped",
            level: "warn",
            server: None,
            message: format!("Skipped: {label} was due while the panel wasn't running."),
            data: None,
        });
        Ok(())
    }
}

/// Warns players before a restart or update: the warnings listed longest first,
/// then the final "now". Does nothing with no warnings, or when the server is down.
/// Stops quietly if the server goes away partway.
pub fn run_countdown<E: Executor + ?Sized, C: Clock + ?Sized>(
    exec: &E,
    clock: &C,
    server: &str,
    minutes: &[u32],
    action: &str,
) {
    if minutes.is_empty() || !exec.is_running(server) {
        return;
    }
    let mut steps = minutes.to_vec();
    steps.sort_by(|a, b| b.cmp(a));
    let Some(&first) = steps.first() else {
        return;
    };
    let mut remaining = first;
    for step in steps {
        clock.sleep_ms(minutes_ms(remaining.saturating_sub(step)));
        if !exec.is_running(server) {
            return;
        }
        exec.warn_players(
            server,
            &format!(
                "Server {action} in {}. Please find a safe place to log off.",
                plural_minutes(step)
            ),
        );
        remaining = step;
    }
    clock.sleep_ms(minutes_ms(remaining));
    exec.warn_players(server, &format!("Server {action} now."));
}

fn minutes_ms(minutes: u32) -> u64 {
    u64::from(minutes) * 60_000
}

fn plural_minutes(n: u32) -> String {
    if n == 1 {
        "1 minute".to_string()
    } else {
        format!("{n} minutes")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn plural_minutes_reads_naturally() {
        assert_eq!(plural_minutes(1), "1 minute");
        assert_eq!(plural_minutes(5), "5 minutes");
    }
}
