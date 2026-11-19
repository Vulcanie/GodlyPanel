//! One reading of the PC and of every server, for the history charts (Node's metricsSampler.js).
//!
//! The readings come through the `Stats` trait, so the sampler runs without the machine. A failed
//! lookup is `None`: the cpu and memory readings are then left out of the sample, not written as 0.

use std::io;

use crate::metrics::Metrics;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemStats {
    pub cpu_percent: f64,
    pub used_mem_mb: f64,
    pub used_mem_percent: f64,
}

/// One server's use, as the lookup reports it. A missing cpu or memory figure is left out.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerStat {
    pub name: String,
    pub cpu_percent: Option<f64>,
    pub ram_mb: Option<f64>,
}

/// What the panel knows about a server right now (Node's `serverStatus`).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerState {
    pub name: String,
    pub online: bool,
    pub player_count: Option<u32>,
}

pub trait Stats {
    /// The PC's figures, or `None` when the lookup failed.
    fn system(&self) -> Option<SystemStats>;
    /// Each server's figures, or `None` when the lookup failed. `max_age_ms` lets a recent answer be reused.
    fn servers(&self, max_age_ms: u64) -> Option<Vec<ServerStat>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplerConfig {
    pub enabled: bool,
    pub sample_sec: u64,
}

/// Takes one reading. Does nothing when metrics are off.
pub async fn sample_once(
    store: &Metrics,
    config: &SamplerConfig,
    stats: &dyn Stats,
    servers: &[ServerState],
    now: i64,
) -> io::Result<()> {
    if !config.enabled {
        return Ok(());
    }
    if let Some(sys) = stats.system() {
        store
            .add_sample(
                "system",
                &[
                    ("cpu", sys.cpu_percent),
                    ("ramMB", sys.used_mem_mb),
                    ("ramPercent", sys.used_mem_percent),
                ],
                now,
            )
            .await?;
    }

    let max_age = (config.sample_sec.saturating_mul(1000).saturating_sub(2000)).max(1000);
    let stats_list = stats.servers(max_age);
    for server in servers {
        // The last entry wins, as a JS Map built from the list does.
        let stat = stats_list
            .as_ref()
            .and_then(|list| list.iter().rev().find(|s| s.name == server.name));
        // Use is known when the lookup worked and found the game, or worked and the game is down.
        let known = stats_list.is_some() && (stat.is_some() || !server.online);
        let mut values: Vec<(&str, f64)> = Vec::with_capacity(4);
        if known {
            values.push(("cpu", stat.and_then(|s| s.cpu_percent).unwrap_or(0.0)));
            values.push(("ramMB", stat.and_then(|s| s.ram_mb).unwrap_or(0.0)));
        }
        let players = if server.online {
            f64::from(server.player_count.unwrap_or(0))
        } else {
            0.0
        };
        values.push(("players", players));
        values.push(("up", if server.online { 1.0 } else { 0.0 }));
        store
            .add_sample(&format!("server:{}", server.name), &values, now)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::cell::RefCell;

    const MIN: i64 = 60_000;

    struct FakeStats {
        system: Option<SystemStats>,
        servers: Option<Vec<ServerStat>>,
        asked_age: RefCell<Vec<u64>>,
    }

    impl Stats for FakeStats {
        fn system(&self) -> Option<SystemStats> {
            self.system
        }
        fn servers(&self, max_age_ms: u64) -> Option<Vec<ServerStat>> {
            self.asked_age.borrow_mut().push(max_age_ms);
            self.servers.clone()
        }
    }

    fn stats(servers: Option<Vec<ServerStat>>) -> FakeStats {
        FakeStats {
            system: Some(SystemStats {
                cpu_percent: 12.5,
                used_mem_mb: 4000.0,
                used_mem_percent: 40.0,
            }),
            servers,
            asked_age: RefCell::new(Vec::new()),
        }
    }

    fn state(name: &str, online: bool, players: Option<u32>) -> ServerState {
        ServerState {
            name: name.to_string(),
            online,
            player_count: players,
        }
    }

    fn config(enabled: bool) -> SamplerConfig {
        SamplerConfig {
            enabled,
            sample_sec: 30,
        }
    }

    async fn minute_of(store: &Metrics, key: &str, now: i64) -> serde_json::Value {
        store.flush_all(now + MIN).await.unwrap();
        store.read_minutes(key, 3_600_000, now + MIN).await.unwrap()[0].clone()
    }

    #[tokio::test]
    async fn nothing_is_written_when_metrics_are_off() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Metrics::new(tmp.path());
        let fake = stats(Some(Vec::new()));
        sample_once(
            &store,
            &config(false),
            &fake,
            &[state("A", true, Some(3))],
            0,
        )
        .await
        .unwrap();
        assert!(!store.dir().exists());
        assert!(fake.asked_age.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_known_server_gets_cpu_memory_players_and_up() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Metrics::new(tmp.path());
        let t0 = 1_700_000_000_000_i64.div_euclid(MIN) * MIN;
        let fake = stats(Some(vec![ServerStat {
            name: "A".into(),
            cpu_percent: Some(7.0),
            ram_mb: Some(1200.0),
        }]));
        sample_once(
            &store,
            &config(true),
            &fake,
            &[state("A", true, Some(3))],
            t0,
        )
        .await
        .unwrap();
        let point = minute_of(&store, "server:A", t0).await;
        assert_eq!(point["cpu"], 7);
        assert_eq!(point["ramMB"], 1200);
        assert_eq!(point["players"], 3);
        assert_eq!(point["up"], 1);
        let system = minute_of(&store, "system", t0).await;
        assert_eq!(system["ramMB"], 4000);
    }

    #[tokio::test]
    async fn a_failed_lookup_leaves_cpu_and_memory_out_but_keeps_players() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Metrics::new(tmp.path());
        let t0 = 1_700_000_000_000_i64.div_euclid(MIN) * MIN;
        let fake = stats(None);
        sample_once(
            &store,
            &config(true),
            &fake,
            &[
                state("online", true, Some(2)),
                state("offline", false, None),
            ],
            t0,
        )
        .await
        .unwrap();
        let online = minute_of(&store, "server:online", t0).await;
        assert!(online.get("cpu").is_none() && online.get("ramMB").is_none());
        assert_eq!(online["players"], 2);
        let offline = minute_of(&store, "server:offline", t0).await;
        assert!(
            offline.get("cpu").is_none(),
            "a down server with no lookup is unknown too"
        );
        assert_eq!(offline["up"], 0);
        let system = minute_of(&store, "system", t0).await;
        assert_eq!(
            system["cpu"], 12.5,
            "the PC's own lookup worked, so it is still recorded"
        );
    }

    #[tokio::test]
    async fn a_running_game_missing_from_the_list_is_unknown_not_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Metrics::new(tmp.path());
        let t0 = 1_700_000_000_000_i64.div_euclid(MIN) * MIN;
        let fake = stats(Some(Vec::new()));
        sample_once(
            &store,
            &config(true),
            &fake,
            &[state("gone", true, Some(1))],
            t0,
        )
        .await
        .unwrap();
        let point = minute_of(&store, "server:gone", t0).await;
        assert!(point.get("cpu").is_none());
        assert_eq!(point["up"], 1);
    }

    #[tokio::test]
    async fn a_stopped_server_found_in_the_list_still_reports_zero_players() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Metrics::new(tmp.path());
        let t0 = 1_700_000_000_000_i64.div_euclid(MIN) * MIN;
        let fake = stats(Some(vec![ServerStat {
            name: "down".into(),
            cpu_percent: None,
            ram_mb: None,
        }]));
        sample_once(
            &store,
            &config(true),
            &fake,
            &[state("down", false, Some(9))],
            t0,
        )
        .await
        .unwrap();
        let point = minute_of(&store, "server:down", t0).await;
        assert_eq!(
            point["cpu"], 0,
            "a missing figure for a found server counts as 0"
        );
        assert_eq!(point["players"], 0);
        assert_eq!(point["up"], 0);
    }

    #[tokio::test]
    async fn the_lookup_may_reuse_answers_up_to_most_of_a_sample_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Metrics::new(tmp.path());
        let fake = stats(Some(Vec::new()));
        let cfg = SamplerConfig {
            enabled: true,
            sample_sec: 30,
        };
        sample_once(&store, &cfg, &fake, &[], 0).await.unwrap();
        assert_eq!(*fake.asked_age.borrow(), vec![28_000]);
        let short = SamplerConfig {
            enabled: true,
            sample_sec: 1,
        };
        sample_once(&store, &short, &fake, &[], 0).await.unwrap();
        assert_eq!(fake.asked_age.borrow()[1], 1000, "never below one second");
    }
}
