//! Taking over servers that are already running (ADR-012).
//!
//! The panel restarting must not stop games, and servers that Node started before the switch to Rust must keep running. So on
//! start-up, and whenever the registry has lost track, the engine looks for each server's program and records it again.
//! The order is from most to least certain: the recorded process (id, image name and start time all still match), then any
//! program with the server's image name running from inside its folders, then whatever listens on the server's ports under
//! that image name.

use gp_platform::ProcInfo;

use crate::control::Engine;
use crate::entry::ServerEntry;
use crate::intent::Desired;

/// How a running server was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adopted {
    /// Already recorded, and the record still names that very process.
    Recorded(u32),
    /// Found among the processes running from the server's folders, and recorded.
    Scanned(u32),
    /// Found by what listens on the server's ports, and recorded.
    ByPort(u32),
    /// Nothing of this server is running (or it can't be told apart from another server's).
    Nothing,
}

impl Adopted {
    pub fn pid(self) -> Option<u32> {
        match self {
            Adopted::Recorded(p) | Adopted::Scanned(p) | Adopted::ByPort(p) => Some(p),
            Adopted::Nothing => None,
        }
    }
}

/// The program that stands for a group of processes: the one whose parent is not among them. (A launcher and the game it
/// started are both "the server's"; stopping and watching go by the launcher.)
fn head_of(group: &[ProcInfo]) -> Option<&ProcInfo> {
    group
        .iter()
        .find(|p| !group.iter().any(|q| Some(q.pid) == p.parent))
        .or_else(|| group.first())
}

fn record(engine: &Engine, entry: &ServerEntry, p: &ProcInfo) {
    engine
        .pids
        .record(&entry.name, p.pid, &p.name, Some(p.start_time));
}

/// Find this server's running program and make sure the registry knows it.
pub async fn adopt(engine: &Engine, entry: &ServerEntry) -> Adopted {
    if let Some(pid) = engine.pids.live_pid(&entry.name) {
        return Adopted::Recorded(pid);
    }

    let found = engine.find_processes(entry).await;
    if let Some(p) = head_of(&found.owned) {
        record(engine, entry, p);
        return Adopted::Scanned(p.pid);
    }
    if found.unknown {
        return Adopted::Nothing;
    }

    // Last resort: something with the right image name is listening on this server's port, though not from its folder (a
    // server moved, or started from a script in another place). Without an image name there is nothing to compare, so the
    // port alone is never enough: it may be another program using the port.
    let Some(image) = entry
        .process_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_lowercase)
    else {
        return Adopted::Nothing;
    };
    let ports: Vec<u16> = [entry.port, entry.query_port, entry.rcon_port]
        .into_iter()
        .flatten()
        .collect();
    if ports.is_empty() {
        return Adopted::Nothing;
    }
    // Another server's program is exactly what the folder test exists to keep apart: leave anything it identified as theirs.
    let foreign: Vec<u32> = found.foreign.iter().map(|p| p.pid).collect();
    let by_port = tokio::task::spawn_blocking(move || {
        gp_platform::port_owners(&ports)
            .into_iter()
            .filter(|pid| !foreign.contains(pid))
            .filter_map(gp_platform::process)
            .find(|p| p.name.to_lowercase() == image)
    })
    .await
    .ok()
    .flatten();
    match by_port {
        Some(p) => {
            record(engine, entry, &p);
            Adopted::ByPort(p.pid)
        }
        None => Adopted::Nothing,
    }
}

/// Adopt every server at once, on start-up. A server found running is recorded as meant to be running if nothing says
/// otherwise, so that its crashing later is noticed. Returns what was found for each.
pub async fn adopt_all(engine: &Engine) -> Vec<(String, Adopted)> {
    let mut out = Vec::new();
    for entry in engine.servers.all().iter() {
        let found = adopt(engine, entry).await;
        if found.pid().is_some() && engine.intent.get(&entry.name).is_none() {
            engine.intent.set(&entry.name, Desired::Running);
        }
        out.push((entry.name.clone(), found));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn proc(pid: u32, parent: Option<u32>) -> ProcInfo {
        ProcInfo {
            pid,
            parent,
            name: "g".into(),
            exe: None,
            command_line: None,
            start_time: 0,
        }
    }

    #[test]
    fn the_launcher_stands_for_the_group() {
        let group = vec![proc(20, Some(10)), proc(10, Some(1)), proc(30, Some(10))];
        assert_eq!(head_of(&group).unwrap().pid, 10);
        assert!(head_of(&[]).is_none());
    }

    #[test]
    fn adopted_reports_its_pid() {
        assert_eq!(Adopted::Scanned(7).pid(), Some(7));
        assert_eq!(Adopted::Nothing.pid(), None);
    }
}
