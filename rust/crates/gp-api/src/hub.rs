//! The live-update hub (port of `services/sseHub.js`): every open `/api/events` stream, and who may be sent what.
//!
//! Streams are bounded queues. A browser that stops reading fills its queue and is dropped, as Node dropped one whose unsent
//! data passed 1 MB; the page reconnects by itself and is told the current state again.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::access::RoleBook;
use crate::identity::Identity;

/// Per group: one machine's panel only needs to stop a misbehaving client from opening connections without limit.
pub const MAX_CLIENTS: usize = 32;
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// Messages a stream may have waiting before it is cut.
const QUEUE: usize = 256;

/// One line of a stream, already framed (`data: ...\n\n`).
pub type Frame = Arc<str>;

/// Who an event is for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Audience {
    /// Every signed-in viewer.
    All,
    /// Administrators only.
    Admin,
    /// Everyone signed in except administrators.
    NonAdmin,
    /// People holding a permission, judged by the role that applies on `server`; with a server named, also only those who may
    /// reach that server at all (a moderator limited to some servers does not hear about the rest).
    #[serde(rename_all = "camelCase")]
    Permission {
        permission: String,
        #[serde(default)]
        server: Option<String>,
    },
}

/// What the hub remembers about a stream's owner.
#[derive(Debug, Clone, Default)]
pub struct Viewer {
    pub user_id: Option<String>,
    pub sid: Option<String>,
    pub role: Option<String>,
    pub servers: Option<Vec<String>>,
    pub server_roles: Option<BTreeMap<String, String>>,
}

impl Viewer {
    pub fn of(identity: Option<&Identity>) -> Viewer {
        match identity {
            Some(i) => Viewer {
                user_id: Some(i.id.clone()),
                sid: Some(i.sid.clone()),
                role: Some(i.role.clone()),
                servers: i.servers.clone(),
                server_roles: i.server_roles.clone(),
            },
            None => Viewer::default(),
        }
    }

    /// The role that applies on a server: a per-server role when there is one (never `admin`, so writing one entry can't make
    /// anyone admin of a server), otherwise the account's own.
    fn role_for(&self, server: Option<&str>) -> Option<&str> {
        if let (Some(server), Some(map)) = (server, &self.server_roles) {
            if let Some(role) = map.get(server).filter(|r| r.as_str() != "admin") {
                return Some(role);
            }
        }
        self.role.as_deref()
    }

    fn can(&self, book: &RoleBook, permission: &str, server: Option<&str>) -> bool {
        self.role_for(server)
            .is_some_and(|role| book.can(role, permission))
    }

    fn may_reach(&self, server: &str) -> bool {
        self.role.as_deref() == Some("admin")
            || self
                .servers
                .as_ref()
                .is_none_or(|list| list.iter().any(|s| s == server))
    }

    /// Whether this viewer is sent an event meant for `audience`.
    pub fn is_in(&self, audience: &Audience, book: &RoleBook) -> bool {
        match audience {
            Audience::All => self.role.is_some(),
            Audience::Admin => self.role.as_deref() == Some("admin"),
            Audience::NonAdmin => self.role.as_ref().is_some_and(|r| r != "admin"),
            Audience::Permission { permission, server } => {
                self.can(book, permission, server.as_deref())
                    && server.as_deref().is_none_or(|s| self.may_reach(s))
            }
        }
    }
}

struct Client {
    id: u64,
    viewer: Viewer,
    group: Option<String>,
    address: Option<String>,
    tx: mpsc::Sender<Frame>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    clients: Vec<Client>,
}

/// Every open stream.
#[derive(Default)]
pub struct Hub {
    inner: Mutex<Inner>,
}

/// Why a stream was refused.
#[derive(Debug, PartialEq, Eq)]
pub struct TooMany;

pub fn frame(payload: &Value) -> Frame {
    Arc::from(format!("data: {payload}\n\n"))
}

impl Hub {
    pub fn new() -> Hub {
        Hub::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Open a stream. `group` and `address` keep one kind of viewer from crowding out the rest: clients of a group are counted
    /// among themselves, and one address may hold only `per_address` of them. The first frame, `connected`, is already queued.
    pub fn connect(
        &self,
        viewer: Viewer,
        group: Option<String>,
        address: Option<String>,
        max_group: usize,
        per_address: usize,
    ) -> Result<mpsc::Receiver<Frame>, TooMany> {
        let mut inner = self.lock();
        let mine: Vec<&Client> = inner.clients.iter().filter(|c| c.group == group).collect();
        if mine.len() >= max_group
            || address.as_ref().is_some_and(|a| {
                mine.iter()
                    .filter(|c| c.address.as_ref() == Some(a))
                    .count()
                    >= per_address
            })
        {
            return Err(TooMany);
        }
        let (tx, rx) = mpsc::channel(QUEUE);
        let _ = tx.try_send(frame(
            &json!({ "type": "connected", "timestamp": crate::identity::now_ms() }),
        ));
        inner.next_id += 1;
        let id = inner.next_id;
        inner.clients.push(Client {
            id,
            viewer,
            group,
            address,
            tx,
        });
        Ok(rx)
    }

    /// Send what `pick` chooses for each stream (`None` skips it). A stream whose queue is full or whose reader has gone is cut.
    pub fn send_where(&self, pick: impl Fn(&Viewer) -> Option<Frame>) {
        let mut inner = self.lock();
        let mut dead = Vec::new();
        for c in &inner.clients {
            let Some(f) = pick(&c.viewer) else { continue };
            if c.tx.try_send(f).is_err() {
                dead.push(c.id);
            }
        }
        inner.clients.retain(|c| !dead.contains(&c.id));
    }

    /// Send one event to everyone it is for.
    pub fn broadcast(&self, payload: &Value, audience: &Audience, book: &RoleBook) {
        let f = frame(payload);
        self.send_where(|v| v.is_in(audience, book).then(|| f.clone()));
    }

    /// Send one event to every stream.
    pub fn broadcast_all(&self, payload: &Value) {
        let f = frame(payload);
        self.send_where(|_| Some(f.clone()));
    }

    /// The beat that keeps idle streams from being closed by whatever sits between the browser and here.
    pub fn heartbeat(&self) {
        let f: Frame = Arc::from("data: {}\n\n");
        self.send_where(|_| Some(f.clone()));
    }

    /// Cut the streams the test accepts (`dropSessionsFor`, `dropStreamsForSession`).
    pub fn drop_where(&self, test: impl Fn(&Viewer) -> bool) -> usize {
        let mut inner = self.lock();
        let before = inner.clients.len();
        inner.clients.retain(|c| !test(&c.viewer));
        before - inner.clients.len()
    }

    /// Streams currently open, counting only those whose reader is still there.
    pub fn count(&self) -> usize {
        let mut inner = self.lock();
        inner.clients.retain(|c| !c.tx.is_closed());
        inner.clients.len()
    }
}

/// Beat every `HEARTBEAT` until dropped.
pub fn spawn_heartbeat(hub: Arc<Hub>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(HEARTBEAT);
        tick.tick().await;
        loop {
            tick.tick().await;
            hub.heartbeat();
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn viewer(role: &str, servers: Option<&[&str]>) -> Viewer {
        Viewer {
            user_id: Some(format!("u-{role}")),
            sid: Some(format!("s-{role}")),
            role: Some(role.into()),
            servers: servers.map(|l| l.iter().map(|s| (*s).to_string()).collect()),
            server_roles: None,
        }
    }

    fn book() -> RoleBook {
        RoleBook::default()
    }

    fn text(f: &Frame) -> String {
        f.to_string()
    }

    #[test]
    fn a_new_stream_is_told_it_is_connected() {
        let hub = Hub::new();
        let mut rx = hub
            .connect(viewer("guest", None), None, None, MAX_CLIENTS, usize::MAX)
            .unwrap();
        let first = text(&rx.try_recv().unwrap());
        assert!(
            first.starts_with("data: {\"type\":\"connected\""),
            "{first}"
        );
        assert!(first.ends_with("\n\n"));
    }

    #[test]
    fn events_go_only_to_their_audience() {
        let hub = Hub::new();
        let mut admin = hub
            .connect(viewer("admin", None), None, None, 32, 99)
            .unwrap();
        let mut moderator = hub
            .connect(viewer("moderator", Some(&["A"])), None, None, 32, 99)
            .unwrap();
        let mut guest = hub
            .connect(viewer("guest", None), None, None, 32, 99)
            .unwrap();
        for rx in [&mut admin, &mut moderator, &mut guest] {
            rx.try_recv().unwrap(); // connected
        }
        let book = book();
        hub.broadcast(&json!({"type": "x"}), &Audience::Admin, &book);
        assert!(admin.try_recv().is_ok());
        assert!(moderator.try_recv().is_err());
        assert!(guest.try_recv().is_err());

        // The moderator holds activity.view but is limited to server A.
        let about = |server: &str| Audience::Permission {
            permission: "activity.view".into(),
            server: Some(server.into()),
        };
        hub.broadcast(&json!({"type": "a"}), &about("A"), &book);
        hub.broadcast(&json!({"type": "b"}), &about("B"), &book);
        assert!(text(&moderator.try_recv().unwrap()).contains("\"a\""));
        assert!(moderator.try_recv().is_err(), "B is not theirs");
        assert!(admin.try_recv().is_ok() && admin.try_recv().is_ok());
        assert!(guest.try_recv().is_err(), "guests hold no permissions");

        hub.broadcast(&json!({"type": "rest"}), &Audience::NonAdmin, &book);
        assert!(admin.try_recv().is_err());
        assert!(moderator.try_recv().is_ok() && guest.try_recv().is_ok());

        hub.broadcast(&json!({"type": "all"}), &Audience::All, &book);
        assert!(guest.try_recv().is_ok());
    }

    #[test]
    fn streams_are_capped_per_group_and_address() {
        let hub = Hub::new();
        let keep: Vec<_> = (0..2)
            .map(|_| {
                hub.connect(
                    viewer("guest", None),
                    Some("g".into()),
                    Some("1.1.1.1".into()),
                    3,
                    2,
                )
                .unwrap()
            })
            .collect();
        assert!(hub
            .connect(
                viewer("guest", None),
                Some("g".into()),
                Some("1.1.1.1".into()),
                3,
                2
            )
            .is_err());
        assert!(hub
            .connect(
                viewer("guest", None),
                Some("g".into()),
                Some("2.2.2.2".into()),
                3,
                2
            )
            .is_ok());
        // The group is full now; another group is not affected.
        assert!(hub
            .connect(
                viewer("guest", None),
                Some("g".into()),
                Some("3.3.3.3".into()),
                3,
                2
            )
            .is_err());
        assert!(hub.connect(viewer("guest", None), None, None, 3, 2).is_ok());
        drop(keep);
    }

    #[test]
    fn a_stream_that_stops_reading_is_cut() {
        let hub = Hub::new();
        let mut slow = hub
            .connect(viewer("guest", None), None, None, 32, 99)
            .unwrap();
        let _fast = hub
            .connect(viewer("guest", None), None, None, 32, 99)
            .unwrap();
        for i in 0..(QUEUE + 5) {
            // `_fast` is never read either, so both fill; what matters is that neither blocks the sender.
            hub.broadcast_all(&json!({ "n": i }));
        }
        assert_eq!(hub.count(), 0, "both queues were full");
        assert!(slow.try_recv().is_ok(), "what was queued can still be read");
    }

    #[test]
    fn a_closed_reader_is_forgotten() {
        let hub = Hub::new();
        let rx = hub
            .connect(viewer("guest", None), None, None, 32, 99)
            .unwrap();
        assert_eq!(hub.count(), 1);
        drop(rx);
        assert_eq!(hub.count(), 0);
    }

    #[test]
    fn streams_can_be_dropped_by_user_or_sign_in() {
        let hub = Hub::new();
        let _a = hub
            .connect(viewer("admin", None), None, None, 32, 99)
            .unwrap();
        let _b = hub
            .connect(viewer("guest", None), None, None, 32, 99)
            .unwrap();
        assert_eq!(
            hub.drop_where(|v| v.user_id.as_deref() == Some("u-admin")),
            1
        );
        assert_eq!(hub.drop_where(|v| v.sid.as_deref() == Some("s-guest")), 1);
        assert_eq!(hub.count(), 0);
    }

    #[test]
    fn a_per_server_role_applies_on_that_server_but_admin_never_does() {
        let mut v = viewer("guest", None);
        v.server_roles = Some(BTreeMap::from([
            ("A".to_string(), "moderator".to_string()),
            ("B".to_string(), "admin".to_string()),
        ]));
        let book = book();
        let on = |s: &str| Audience::Permission {
            permission: "server.backup".into(),
            server: Some(s.into()),
        };
        assert!(v.is_in(&on("A"), &book));
        assert!(!v.is_in(&on("B"), &book), "an admin entry is ignored");
        assert!(!v.is_in(&on("C"), &book));
    }
}
