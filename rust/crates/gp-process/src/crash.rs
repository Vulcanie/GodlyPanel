//! When does a server count as crashed, and when should the panel stop trying? (port of `services/crashPolicy.js`)
//!
//! A pure function so every case can be tested without a game or a clock.
//!
//! The panel only judges a server it has watched come online: a server that was never up (the panel just started, or it was
//! started and failed to load) isn't a "crash", and restarting it in a loop would only hide a real problem. Whether it should
//! start with the panel at all is a separate per-server setting.

/// What the policy remembers about one server between looks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The server has been seen online, so its going down now counts as a crash.
    pub up: bool,
    pub down_since: Option<u64>,
    /// When the panel started (or restarted) it and is waiting for it to load.
    pub pending_since: Option<u64>,
    pub restarts: Vec<u64>,
    pub gave_up: bool,
    pub unresponsive: bool,
}

/// What was seen this time.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    pub online: bool,
    /// Whether the program is still running, when that can be told (`None` = can't tell).
    pub alive: Option<bool>,
    pub now: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub grace_ms: u64,
    pub max_restarts: usize,
    pub window_ms: u64,
    pub startup_grace_ms: u64,
    /// Restart a program that is running but has not answered for this long (`None` = never).
    pub hang_restart_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Recovered,
    Restart,
    GiveUp,
    Unresponsive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Crashed,
    StartTimeout,
    Hung,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub state: State,
    pub action: Option<Action>,
    pub reason: Option<Reason>,
}

fn nothing(state: State) -> Decision {
    Decision {
        state,
        action: None,
        reason: None,
    }
}

pub fn step(state: &State, seen: Seen, cfg: &Config) -> Decision {
    let now = seen.now;
    let mut next = state.clone();
    next.restarts
        .retain(|t| now.saturating_sub(*t) < cfg.window_ms);

    if seen.online {
        let recovered = state.pending_since.is_some();
        next.up = true;
        next.down_since = None;
        next.pending_since = None;
        next.unresponsive = false;
        return Decision {
            state: next,
            action: recovered.then_some(Action::Recovered),
            reason: None,
        };
    }
    if next.gave_up || (!next.up && next.pending_since.is_none()) {
        return nothing(next);
    }

    let down_since = *next.down_since.get_or_insert(now);
    if now.saturating_sub(down_since) < cfg.grace_ms {
        return nothing(next);
    }
    // A restart the panel started is given time to load before it is judged, but only while the program is still there: one
    // that has already gone isn't loading.
    if let Some(pending) = next.pending_since {
        if seen.alive != Some(false) && now.saturating_sub(pending) < cfg.startup_grace_ms {
            return nothing(next);
        }
    }

    // Still running but not answering: a hang, or a slow load. Restarting would kill a world that may be mid-save, so by
    // default say so and leave it. A server set to restart when unresponsive is given the configured time first.
    let mut reason = if next.pending_since.is_some() {
        Reason::StartTimeout
    } else {
        Reason::Crashed
    };
    if seen.alive == Some(true) {
        match cfg.hang_restart_ms {
            Some(limit) if now.saturating_sub(down_since) >= limit => reason = Reason::Hung,
            _ => {
                let first = !next.unresponsive;
                next.unresponsive = true;
                return Decision {
                    state: next,
                    action: first.then_some(Action::Unresponsive),
                    reason: None,
                };
            }
        }
    }

    if next.restarts.len() >= cfg.max_restarts {
        next.gave_up = true;
        return Decision {
            state: next,
            action: Some(Action::GiveUp),
            reason: Some(reason),
        };
    }
    next.restarts.push(now);
    next.pending_since = Some(now);
    next.down_since = Some(now);
    Decision {
        state: next,
        action: Some(Action::Restart),
        reason: Some(reason),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    const CFG: Config = Config {
        grace_ms: 10_000,
        max_restarts: 3,
        window_ms: 600_000,
        startup_grace_ms: 300_000,
        hang_restart_ms: None,
    };

    fn seen(online: bool, alive: Option<bool>, now: u64) -> Seen {
        Seen { online, alive, now }
    }

    fn up() -> State {
        State {
            up: true,
            ..State::default()
        }
    }

    #[test]
    fn a_server_never_seen_online_is_left_alone() {
        let d = step(&State::default(), seen(false, Some(false), 1_000_000), &CFG);
        assert_eq!(d.action, None);
    }

    #[test]
    fn going_down_is_forgiven_for_the_grace_period_then_restarted() {
        let d = step(&up(), seen(false, Some(false), 1000), &CFG);
        assert_eq!(d.action, None);
        assert_eq!(d.state.down_since, Some(1000));
        let d = step(&d.state, seen(false, Some(false), 5000), &CFG);
        assert_eq!(d.action, None);
        let d = step(&d.state, seen(false, Some(false), 11_000), &CFG);
        assert_eq!(d.action, Some(Action::Restart));
        assert_eq!(d.reason, Some(Reason::Crashed));
        assert_eq!(d.state.pending_since, Some(11_000));
        assert_eq!(d.state.restarts, vec![11_000]);
    }

    #[test]
    fn a_blip_that_comes_back_within_grace_is_nothing() {
        let d = step(&up(), seen(false, Some(true), 1000), &CFG);
        let d = step(&d.state, seen(true, Some(true), 3000), &CFG);
        assert_eq!(d.action, None);
        assert_eq!(d.state.down_since, None);
    }

    #[test]
    fn a_restarted_server_gets_time_to_load_while_its_program_is_there() {
        let mut s = up();
        s.pending_since = Some(0);
        s.down_since = Some(0);
        let d = step(&s, seen(false, Some(true), 120_000), &CFG);
        assert_eq!(d.action, None, "still loading");
        assert!(!d.state.unresponsive);
        let d = step(&d.state, seen(false, Some(false), 120_000), &CFG);
        assert_eq!(d.action, Some(Action::Restart), "program gone: not loading");
        assert_eq!(d.reason, Some(Reason::StartTimeout));
    }

    #[test]
    fn coming_online_after_a_restart_is_recovery() {
        let mut s = up();
        s.pending_since = Some(0);
        let d = step(&s, seen(true, Some(true), 50_000), &CFG);
        assert_eq!(d.action, Some(Action::Recovered));
        assert_eq!(d.state.pending_since, None);
        assert_eq!(
            step(&d.state, seen(true, Some(true), 60_000), &CFG).action,
            None
        );
    }

    #[test]
    fn it_gives_up_after_too_many_restarts_in_the_window() {
        let mut s = up();
        s.restarts = vec![1000, 2000, 3000];
        s.down_since = Some(0);
        let d = step(&s, seen(false, Some(false), 20_000), &CFG);
        assert_eq!(d.action, Some(Action::GiveUp));
        assert!(d.state.gave_up);
        // Once given up, nothing more happens.
        assert_eq!(
            step(&d.state, seen(false, Some(false), 90_000), &CFG).action,
            None
        );
    }

    #[test]
    fn old_restarts_fall_out_of_the_window() {
        let mut s = up();
        s.restarts = vec![1000, 2000, 3000];
        s.down_since = Some(700_000);
        let d = step(&s, seen(false, Some(false), 720_000), &CFG);
        assert_eq!(d.action, Some(Action::Restart));
        assert_eq!(d.state.restarts, vec![720_000]);
    }

    #[test]
    fn a_running_but_silent_program_is_reported_once_and_left_alone() {
        let mut s = up();
        s.down_since = Some(0);
        let d = step(&s, seen(false, Some(true), 30_000), &CFG);
        assert_eq!(d.action, Some(Action::Unresponsive));
        assert!(d.state.unresponsive);
        assert_eq!(
            step(&d.state, seen(false, Some(true), 60_000), &CFG).action,
            None
        );
    }

    #[test]
    fn a_hung_program_is_restarted_when_the_server_asks_for_it() {
        let cfg = Config {
            hang_restart_ms: Some(120_000),
            ..CFG
        };
        let mut s = up();
        s.down_since = Some(0);
        assert_eq!(
            step(&s, seen(false, Some(true), 60_000), &cfg).action,
            Some(Action::Unresponsive)
        );
        let d = step(&s, seen(false, Some(true), 130_000), &cfg);
        assert_eq!(d.action, Some(Action::Restart));
        assert_eq!(d.reason, Some(Reason::Hung));
    }

    #[test]
    fn an_unknown_program_state_is_judged_as_not_running() {
        let mut s = up();
        s.down_since = Some(0);
        let d = step(&s, seen(false, None, 30_000), &CFG);
        assert_eq!(d.action, Some(Action::Restart));
    }
}
