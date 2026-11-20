//! Shell core (ADR-016): where the data lives, the supervisor for the app processes, the single-instance
//! lock, the shell channel to Node, URL rules, and the stack the headless `godlystack` runs.

pub mod channel;
pub mod lock;
pub mod paths;
pub mod stack;
pub mod supervisor;
pub mod urlrules;
