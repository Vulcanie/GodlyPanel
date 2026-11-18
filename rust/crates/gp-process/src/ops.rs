//! One job at a time per server (port of `services/serverOps.js`).
//!
//! A backup, a restart, an update and a delete all touch the same files and processes, and two at once is how a world gets
//! corrupted. Interactive requests are refused when the server is busy (the person can try again); scheduled work waits its turn.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::oneshot;

/// Refusal because another job holds the server. Maps to HTTP 409 `server_busy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyError {
    pub name: String,
    pub op: String,
}

impl fmt::Display for BusyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is busy ({}). Try again when it has finished.",
            self.name, self.op
        )
    }
}

impl std::error::Error for BusyError {}

/// Something the panel shows: this server's current job started, changed or ended (`operation` is `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpEvent {
    pub server_name: String,
    pub operation: Option<String>,
}

type Listener = Arc<dyn Fn(OpEvent) + Send + Sync>;

struct Active {
    op: String,
    since: u64,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    active: HashMap<String, Active>,
    /// Callers queued behind a running job, first come first served.
    waiting: HashMap<String, VecDeque<oneshot::Sender<()>>>,
}

struct Inner {
    state: Mutex<State>,
    listener: Option<Listener>,
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ops")
    }
}

/// The per-server job locks. Cheap to clone; all clones share the same locks.
#[derive(Clone)]
pub struct Ops {
    inner: Arc<Inner>,
}

/// Holding this is holding the server's lock; dropping it releases the lock and wakes the next waiter.
#[derive(Debug)]
pub struct OpGuard {
    inner: Arc<Inner>,
    name: String,
    cancelled: Arc<AtomicBool>,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    // A panic while holding the lock cannot leave the maps half-updated (each step is one insert/remove), so carry on.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Ops {
    /// `listener` is told whenever a server's current job changes (the SSE hub, in the daemon).
    pub fn new(listener: Option<Listener>) -> Ops {
        Ops {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                listener,
            }),
        }
    }

    fn announce(&self, name: &str, operation: Option<String>) {
        if let Some(l) = &self.inner.listener {
            l(OpEvent {
                server_name: name.to_string(),
                operation,
            });
        }
    }

    /// The job running on a server right now (`backup`, `restart`, ...), if any.
    pub fn current(&self, name: &str) -> Option<String> {
        lock(&self.inner.state)
            .active
            .get(name)
            .map(|a| a.op.clone())
    }

    /// Every running job as `(server, job, since-ms)`.
    pub fn all(&self) -> Vec<(String, String, u64)> {
        lock(&self.inner.state)
            .active
            .iter()
            .map(|(n, a)| (n.clone(), a.op.clone(), a.since))
            .collect()
    }

    /// Take the lock now or say who has it. Interactive requests use this.
    pub fn try_acquire(&self, name: &str, op: &str) -> Result<OpGuard, BusyError> {
        let guard = {
            let mut st = lock(&self.inner.state);
            if let Some(a) = st.active.get(name) {
                return Err(BusyError {
                    name: name.to_string(),
                    op: a.op.clone(),
                });
            }
            self.insert(&mut st, name, op)
        };
        self.announce(name, Some(op.to_string()));
        Ok(guard)
    }

    /// Wait for the lock. Scheduled work uses this; dropping the future stops the waiting (an abortable wait).
    pub async fn acquire(&self, name: &str, op: &str) -> OpGuard {
        loop {
            let rx = {
                let mut st = lock(&self.inner.state);
                if !st.active.contains_key(name) {
                    let guard = self.insert(&mut st, name, op);
                    drop(st);
                    self.announce(name, Some(op.to_string()));
                    return guard;
                }
                let (tx, rx) = oneshot::channel();
                st.waiting
                    .entry(name.to_string())
                    .or_default()
                    .push_back(tx);
                rx
            };
            // A closed channel (the holder dropped without waking us) just means look again.
            let _ = rx.await;
        }
    }

    fn insert(&self, st: &mut State, name: &str, op: &str) -> OpGuard {
        let cancelled = Arc::new(AtomicBool::new(false));
        st.active.insert(
            name.to_string(),
            Active {
                op: op.to_string(),
                since: crate::now_ms(),
                cancelled: cancelled.clone(),
            },
        );
        OpGuard {
            inner: self.inner.clone(),
            name: name.to_string(),
            cancelled,
        }
    }

    /// Ask whatever holds the lock to stop waiting. Only waiting can be cancelled (for a server to come online), never a copy
    /// or a restore half-done. Returns whether there was a job to ask.
    pub fn cancel(&self, name: &str) -> bool {
        match lock(&self.inner.state).active.get(name) {
            Some(a) => {
                a.cancelled.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    pub fn is_cancelled(&self, name: &str) -> bool {
        lock(&self.inner.state)
            .active
            .get(name)
            .is_some_and(|a| a.cancelled.load(Ordering::SeqCst))
    }

    /// True once the server's lock is free, or false after `limit`.
    pub async fn wait_until_idle(&self, name: &str, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        while self.current(name).is_some() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.current(name).is_none()
    }
}

impl OpGuard {
    /// Change what the holder is described as (`stopping` becoming `backup`) without releasing.
    pub fn set_label(&self, op: &str) {
        let changed = {
            let mut st = lock(&self.inner.state);
            match st.active.get_mut(&self.name) {
                Some(a) if a.op != op => {
                    a.op = op.to_string();
                    true
                }
                _ => false,
            }
        };
        if changed {
            announce(&self.inner, &self.name, Some(op.to_string()));
        }
    }

    /// Has someone asked this job to stop waiting?
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

fn announce(inner: &Inner, name: &str, operation: Option<String>) {
    if let Some(l) = &inner.listener {
        l(OpEvent {
            server_name: name.to_string(),
            operation,
        });
    }
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        let next = {
            let mut st = lock(&self.inner.state);
            st.active.remove(&self.name);
            let queue = st.waiting.get_mut(&self.name);
            let next = queue.and_then(|q| {
                // Skip waiters that gave up (their receiver is gone).
                while let Some(tx) = q.pop_front() {
                    if !tx.is_closed() {
                        return Some(tx);
                    }
                }
                None
            });
            if st.waiting.get(&self.name).is_some_and(VecDeque::is_empty) {
                st.waiting.remove(&self.name);
            }
            next
        };
        announce(&self.inner, &self.name, None);
        if let Some(tx) = next {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_second_job_is_refused_with_the_first_ones_name() {
        let ops = Ops::new(None);
        let _g = ops.try_acquire("a", "backup").unwrap();
        let err = ops.try_acquire("a", "restart").unwrap_err();
        assert_eq!(err.op, "backup");
        assert_eq!(
            err.to_string(),
            "a is busy (backup). Try again when it has finished."
        );
        // Another server is not affected.
        assert!(ops.try_acquire("b", "restart").is_ok());
    }

    #[test]
    fn dropping_the_guard_frees_the_server() {
        let ops = Ops::new(None);
        drop(ops.try_acquire("a", "backup").unwrap());
        assert_eq!(ops.current("a"), None);
        assert!(ops.try_acquire("a", "restart").is_ok());
    }

    #[tokio::test]
    async fn waiters_go_in_order() {
        let ops = Ops::new(None);
        let first = ops.try_acquire("a", "one").unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for i in 0..3 {
            let (ops, order) = (ops.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let _g = ops.acquire("a", "wait").await;
                order.lock().unwrap().push(i);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }));
            // Make sure each one is queued before the next starts.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(first);
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2]);
    }

    #[tokio::test]
    async fn an_abandoned_wait_does_not_block_the_next() {
        let ops = Ops::new(None);
        let first = ops.try_acquire("a", "one").unwrap();
        let o = ops.clone();
        let gives_up = tokio::spawn(async move { o.acquire("a", "x").await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        gives_up.abort();
        let o = ops.clone();
        let waits = tokio::spawn(async move {
            let _g = o.acquire("a", "y").await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(first);
        tokio::time::timeout(Duration::from_secs(2), waits)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn cancel_and_relabel_and_events() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let ops = Ops::new(Some(Arc::new(move |e| s.lock().unwrap().push(e))));
        assert!(!ops.cancel("a"));
        let g = ops.try_acquire("a", "stopping").unwrap();
        assert!(!g.is_cancelled());
        assert!(ops.cancel("a"));
        assert!(g.is_cancelled() && ops.is_cancelled("a"));
        g.set_label("backup");
        assert_eq!(ops.current("a").as_deref(), Some("backup"));
        drop(g);
        let ops_seen: Vec<_> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.operation.clone())
            .collect();
        assert_eq!(
            ops_seen,
            vec![
                Some("stopping".to_string()),
                Some("backup".to_string()),
                None
            ]
        );
    }

    #[tokio::test]
    async fn wait_until_idle_times_out_then_succeeds() {
        let ops = Ops::new(None);
        let g = ops.try_acquire("a", "x").unwrap();
        assert!(!ops.wait_until_idle("a", Duration::from_millis(150)).await);
        drop(g);
        assert!(ops.wait_until_idle("a", Duration::from_millis(150)).await);
    }
}
