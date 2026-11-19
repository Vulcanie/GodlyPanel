//! `schedules.json`: the task list, read tolerantly and written atomically.
//! Mirrors `scheduler.js`: a missing or damaged file is an empty list, tasks are
//! not re-validated on load, and every change is written straight away.

use std::path::PathBuf;

use gp_store::atomic::{read_json, write_json_atomic};
use serde_json::{json, Map, Value};

use crate::schedule::{due_at, iso_from_ms, validate_task, Task, When, Zone};
use crate::Error;

const FILE_VERSION: u64 = 1;

pub struct SchedulerStore {
    path: PathBuf,
    tasks: Vec<Task>,
}

impl SchedulerStore {
    /// Loads the file. A missing, unreadable or malformed file gives an empty list,
    /// and so does a task that does not fit the model (Node keeps such a task as it
    /// is; here it is dropped on the next save).
    pub fn open(path: PathBuf) -> SchedulerStore {
        let tasks = match read_json(&path) {
            Ok(Some(doc)) => doc
                .get("tasks")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|item| serde_json::from_value::<Task>(item.clone()).ok())
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        SchedulerStore { path, tasks }
    }

    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    pub fn get(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// Validates and adds a task, created at `now`. Persists it.
    pub fn add(
        &mut self,
        input: &Value,
        known_servers: &[String],
        now: i64,
        id: String,
        zone: &dyn Zone,
    ) -> Result<Task, Error> {
        let clean = validate_task(input, known_servers, zone)?;
        let created_at = iso_from_ms(now).unwrap_or_default();
        let task = Task::from_clean(id, clean, created_at);
        self.tasks.push(task.clone());
        self.persist()?;
        Ok(task)
    }

    /// Merges `input` over the stored task and validates the result. Returns `None`
    /// when the id is unknown. A changed time, or a task switched back on, counts
    /// from `now`: `createdAt` becomes `now` and `lastRunAt` is cleared.
    pub fn update(
        &mut self,
        id: &str,
        input: &Value,
        now: i64,
        known_servers: &[String],
        zone: &dyn Zone,
    ) -> Result<Option<Task>, Error> {
        let Some(existing) = self.get(id).cloned() else {
            return Ok(None);
        };
        let mut merged = match serde_json::to_value(&existing) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        };
        if let Value::Object(changes) = input {
            for (key, value) in changes {
                merged.insert(key.clone(), value.clone());
            }
        }
        let clean = validate_task(&Value::Object(merged), known_servers, zone)?;

        let rescheduled = clean.when != existing.when || (!existing.enabled && clean.enabled);
        let mut next = existing;
        next.kind = clean.kind;
        next.name = clean.name;
        next.servers = clean.servers;
        next.when = clean.when;
        next.options = clean.options;
        next.enabled = clean.enabled;
        if rescheduled {
            next.created_at = iso_from_ms(now).unwrap_or_default();
            next.last_run_at = None;
        }
        if let Some(slot) = self.tasks.iter_mut().find(|t| t.id == id) {
            *slot = next.clone();
        }
        self.persist()?;
        Ok(Some(next))
    }

    /// Removes a task. `false` when the id is unknown.
    pub fn remove(&mut self, id: &str) -> Result<bool, Error> {
        if !self.tasks.iter().any(|t| t.id == id) {
            return Ok(false);
        }
        self.tasks.retain(|t| t.id != id);
        self.persist()?;
        Ok(true)
    }

    /// A deleted server comes out of every schedule. A schedule left with no
    /// servers is removed.
    pub fn forget_server(&mut self, name: &str) -> Result<(), Error> {
        let before = self.tasks.clone();
        for task in &mut self.tasks {
            task.servers.retain(|s| s != name);
        }
        self.tasks.retain(|t| !t.servers.is_empty());
        if self.tasks != before {
            self.persist()?;
        }
        Ok(())
    }

    /// Applies `change` to the task with `id`, if it is still there.
    pub fn update_in_place(&mut self, id: &str, change: impl FnOnce(&mut Task)) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
            change(task);
        }
    }

    /// Writes the whole file: `{schemaVersion, tasks}`.
    pub fn persist(&self) -> Result<(), Error> {
        let mut list = Vec::with_capacity(self.tasks.len());
        for task in &self.tasks {
            let value = serde_json::to_value(task)
                .map_err(|err| Error::Store(gp_core::error::Error::Json(err.to_string())))?;
            list.push(value);
        }
        let doc = json!({ "schemaVersion": FILE_VERSION, "tasks": list });
        write_json_atomic(&self.path, &doc).map_err(Error::Store)
    }
}

/// The ISO time a task is next due, or `None` if it is off or never due again.
pub fn next_run_at(task: &Task, zone: &dyn Zone) -> Option<String> {
    if !task.enabled {
        return None;
    }
    let due = due_at(task, zone)?;
    if !due.is_finite() {
        return None;
    }
    iso_from_ms(due as i64)
}

/// Whether a task is a one-off. A one-off switches itself off after any run.
pub fn is_once(task: &Task) -> bool {
    matches!(task.when, When::Once { .. })
}
