//! What differs between Windows and Linux when the panel runs game servers: finding processes, finding who owns a port,
//! stopping a process, and starting a server program so that it outlives the panel.
//!
//! Everything here is safe Rust (the workspace forbids `unsafe`): process facts come from `sysinfo`, ports from `netstat`
//! on Windows and `/proc` on Linux, signals from the `kill` program, and the Windows process flags from the standard
//! library's `CommandExt`. The Node equivalent is `src/server/platform/{win32,linux}.js`.

mod control;
mod ports;
mod procs;
mod spawn;

pub use control::{kill_tree, terminate};
pub use ports::{listening_ports_by_pid, port_owners};
pub use procs::{
    find_by_name, image_name_of, list_processes, process, sample_processes, try_find_by_name,
    ProcInfo, Sample,
};
pub use spawn::{spawn_server, tokenize_args, SpawnSpec};

/// True on the platform this was built for; lets callers branch on behaviour (window control, systemd) without `cfg`.
pub const IS_WINDOWS: bool = cfg!(windows);
