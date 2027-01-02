//! Which running programs belong to a server (port of `services/serverProcesses.js`).
//!
//! A program's name alone is not enough: two Valheim servers are both `valheim_server.exe`, and stopping one by name stops both.
//! A process only counts as a server's own if it runs from inside that server's folder. Anything else with the same name is
//! "foreign" and is never touched by Stop.

use std::path::{Component, Path, MAIN_SEPARATOR, MAIN_SEPARATOR_STR};

use gp_platform::ProcInfo;

use crate::entry::ServerEntry;

/// Running programs with the server's name, split by whose they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub owned: Vec<ProcInfo>,
    pub foreign: Vec<ProcInfo>,
    pub has_roots: bool,
    /// The lookup failed, so `owned` and `foreign` mean nothing. Not the same as "nothing is running".
    pub unknown: bool,
}

impl Found {
    /// Is the server's own program running, as far as can be told? When the lookup failed this says yes: it is the safe answer
    /// for refusing a second start, a restore over live files or a delete. A wrong "yes" costs a retry; a wrong "no" costs a
    /// second copy of the game.
    pub fn owned_running(&self) -> bool {
        self.unknown || !self.owned.is_empty()
    }

    /// Has the server's own program definitely gone? Not when the lookup failed: unknown is not "gone".
    pub fn owned_gone(&self) -> bool {
        !self.unknown && self.owned.is_empty()
    }
}

/// Lexically clean a path (`.`, `..`, doubled or trailing separators), fold case on Windows, and unify separators.
fn norm(path: &str) -> String {
    let unified = path.replace(['/', '\\'], MAIN_SEPARATOR_STR);
    let mut parts: Vec<String> = Vec::new();
    for c in Path::new(&unified).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            // After a drive (`C:`) the join below already puts the separator in: a second one would never match a command line.
            Component::RootDir => {
                if parts.is_empty() {
                    parts.push(String::new());
                }
            }
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    let mut text = parts.join(MAIN_SEPARATOR_STR);
    if text.is_empty() && unified.starts_with(MAIN_SEPARATOR) {
        text.push(MAIN_SEPARATOR);
    }
    while text.len() > 1 && text.ends_with(MAIN_SEPARATOR) {
        text.pop();
    }
    if cfg!(windows) {
        text = text.to_lowercase();
    }
    text
}

fn inside(child: &str, parent: &str) -> bool {
    child == parent || child.starts_with(&format!("{parent}{MAIN_SEPARATOR}"))
}

/// Does the program's command line name a file inside this folder? (Slash direction and letter case don't matter.)
fn command_line_inside(command_line: Option<&str>, root: &str) -> bool {
    let Some(line) = command_line.filter(|l| !l.is_empty()) else {
        return false;
    };
    let mut line = line.replace('/', MAIN_SEPARATOR_STR);
    if cfg!(windows) {
        line = line.to_lowercase();
    }
    line.contains(&format!("{root}{MAIN_SEPARATOR}"))
}

/// Split the running programs into the server's own and foreign ones. A program is the server's own when it runs from inside
/// one of the server's folders, or when its command line names a file inside it (a Java server is the JDK's `java` running a jar
/// from the folder). With no folders to go by, every program with a known path counts as own.
pub fn classify(roots: &[String], running: Vec<ProcInfo>) -> Found {
    let roots: Vec<String> = roots
        .iter()
        .filter(|r| !r.is_empty())
        .map(|r| norm(r))
        .collect();
    if roots.is_empty() {
        return Found {
            owned: running.into_iter().filter(|p| p.exe.is_some()).collect(),
            foreign: Vec::new(),
            has_roots: false,
            unknown: false,
        };
    }
    let (mut owned, mut foreign) = (Vec::new(), Vec::new());
    for p in running {
        let exe = p.exe.as_ref().map(|e| norm(&e.to_string_lossy()));
        let is_own = roots.iter().any(|r| {
            exe.as_deref().is_some_and(|e| inside(e, r))
                || command_line_inside(p.command_line.as_deref(), r)
        });
        if is_own {
            owned.push(p);
        } else {
            foreign.push(p);
        }
    }
    Found {
        owned,
        foreign,
        has_roots: true,
        unknown: false,
    }
}

/// Takes out of `owned` the programs started on another port: servers sharing one install folder and program name (ARK
/// maps) are told apart by `Port=` or, for ARK, `RCONPort=`. The game port applies to ARK and to a server whose own launch
/// line declares it; an ARK entry from an older panel may record only the RCON port.
pub fn keep_port(mut found: Found, entry: &ServerEntry) -> Found {
    let ark = entry.kind == "ark";
    let game = entry.port.filter(|port| {
        ark || entry.launch.as_ref().is_some_and(|l| {
            l.args
                .iter()
                .flat_map(|a| a.split_whitespace())
                .chain(l.argv.iter().map(String::as_str))
                .any(|a| a.eq_ignore_ascii_case(&format!("-port={port}")))
        })
    });
    let wanted: Vec<(&str, u16)> = [
        ("port=", game),
        ("rconport=", entry.rcon_port.filter(|_| ark)),
    ]
    .into_iter()
    .filter_map(|(key, port)| port.map(|p| (key, p)))
    .collect();
    if wanted.is_empty() {
        return found;
    }
    let elsewhere = |p: &ProcInfo| {
        p.command_line.as_deref().is_some_and(|line| {
            line.split(|c: char| c.is_whitespace() || c == '?' || c == '"')
                .any(|a| {
                    let a = a.trim_start_matches('-').to_ascii_lowercase();
                    wanted.iter().any(|(key, port)| {
                        a.strip_prefix(key)
                            .and_then(|n| n.parse::<u16>().ok())
                            .is_some_and(|n| n != *port)
                    })
                })
        })
    };
    let (theirs, owned): (Vec<_>, Vec<_>) = found.owned.into_iter().partition(elsewhere);
    found.owned = owned;
    found.foreign.extend(theirs);
    found
}

/// The server's own programs among `all` (one process listing shared by a whole poll cycle). `process_name` is the image name
/// the entry records; an entry without one has nothing to look for.
pub fn find_in(process_name: &str, roots: &[String], all: &[ProcInfo]) -> Found {
    if process_name.trim().is_empty() {
        return Found::default();
    }
    let wanted = process_name.trim().to_lowercase();
    let running: Vec<ProcInfo> = all
        .iter()
        .filter(|p| p.name.to_lowercase() == wanted)
        .cloned()
        .collect();
    classify(roots, running)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::path::PathBuf;

    fn proc(pid: u32, exe: &str, cmd: Option<&str>) -> ProcInfo {
        ProcInfo {
            pid,
            parent: None,
            name: "valheim_server".into(),
            exe: Some(PathBuf::from(exe)),
            command_line: cmd.map(String::from),
            start_time: 0,
        }
    }

    fn sep(p: &str) -> String {
        p.replace('/', MAIN_SEPARATOR_STR)
    }

    /// Older ARK entries record no game port, only the RCON port, which the start line carries too.
    #[test]
    fn an_entry_without_a_game_port_is_told_apart_by_its_rcon_port() {
        let root = sep("/srv/ark");
        let exe = sep("/srv/ark/Server.exe");
        let mine = proc(1, &exe, Some("Server.exe Map_A?listen?RCONPort=26000 -log"));
        let theirs = proc(2, &exe, Some("Server.exe Map_B -RCONPort=26001 -log"));
        let plain = proc(3, &exe, Some("Server.exe Map_C -log"));
        let entry: ServerEntry =
            serde_json::from_str(r#"{"name":"A","type":"ark","rconPort":26000}"#).unwrap();
        let found = keep_port(classify(&[root], vec![mine, theirs, plain]), &entry);
        assert_eq!(
            found.owned.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(found.foreign.iter().map(|p| p.pid).collect::<Vec<_>>(), [2]);
    }

    /// Two maps run one program from one folder. Only the game port on the command line tells them apart.
    #[test]
    fn a_program_on_another_port_is_another_servers() {
        let root = sep("/srv/ark");
        let exe = sep("/srv/ark/Server.exe");
        let mine = proc(1, &exe, Some("Server.exe Map_A -Port=8000 -log"));
        let theirs = proc(2, &exe, Some("Server.exe Map_B -port=8012 -log"));
        let plain = proc(3, &exe, None);
        let entry: ServerEntry =
            serde_json::from_str(r#"{"name":"A","type":"ark","port":8000}"#).unwrap();
        let found = keep_port(classify(&[root], vec![mine, theirs, plain]), &entry);
        assert_eq!(
            found.owned.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(found.foreign.iter().map(|p| p.pid).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn only_programs_inside_the_servers_folder_are_its_own() {
        let a = sep("/srv/a");
        let mine = proc(1, &sep("/srv/a/bin/valheim_server"), None);
        let other = proc(2, &sep("/srv/b/bin/valheim_server"), None);
        let sibling = proc(3, &sep("/srv/ab/valheim_server"), None);
        let found = classify(&[a], vec![mine, other, sibling]);
        assert_eq!(found.owned.iter().map(|p| p.pid).collect::<Vec<_>>(), [1]);
        assert_eq!(
            found.foreign.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(found.has_roots && !found.unknown);
    }

    #[test]
    fn a_java_server_is_known_by_the_jar_in_its_command_line() {
        let root = sep("/srv/mc");
        let java = proc(
            1,
            &sep("/usr/lib/jvm/bin/java"),
            Some("java -jar /srv/mc/server.jar nogui"),
        );
        let elsewhere = proc(
            2,
            &sep("/usr/lib/jvm/bin/java"),
            Some("java -jar /srv/other/x.jar"),
        );
        let found = classify(&[root], vec![java, elsewhere]);
        assert_eq!(found.owned.len(), 1);
        assert_eq!(found.foreign.len(), 1);
    }

    /// Only Windows reads `C:` as a drive, so only there can the drive spoil the match.
    #[cfg(windows)]
    #[test]
    fn a_java_server_on_a_drive_is_known_by_its_command_line() {
        let java = proc(
            1,
            r"C:\Java\bin\java.exe",
            Some(r"java -jar C:\Servers\MC\server.jar nogui"),
        );
        let found = classify(&[r"C:\Servers\mc".to_string()], vec![java]);
        assert_eq!(found.owned.len(), 1);
    }

    #[test]
    fn dot_dot_and_trailing_separators_do_not_fool_it() {
        let root = format!("{}{}", sep("/srv/a/x/.."), MAIN_SEPARATOR);
        let p = proc(1, &sep("/srv/a/bin/g"), None);
        assert_eq!(classify(&[root], vec![p]).owned.len(), 1);
    }

    #[test]
    fn no_folders_means_every_known_program_counts() {
        let mut nopath = proc(2, "x", None);
        nopath.exe = None;
        let found = classify(&[], vec![proc(1, &sep("/a/g"), None), nopath]);
        assert_eq!(found.owned.len(), 1);
        assert!(!found.has_roots);
    }

    #[test]
    fn unknown_is_treated_as_running_and_never_as_gone() {
        let unknown = Found {
            unknown: true,
            ..Found::default()
        };
        assert!(unknown.owned_running());
        assert!(!unknown.owned_gone());
        assert!(Found::default().owned_gone());
    }

    #[test]
    fn find_in_matches_the_image_name_ignoring_case() {
        let all = vec![proc(1, &sep("/srv/a/g"), None)];
        let found = find_in("VALHEIM_SERVER", &[sep("/srv/a")], &all);
        assert_eq!(found.owned.len(), 1);
        assert_eq!(find_in("", &[], &all), Found::default());
    }
}
