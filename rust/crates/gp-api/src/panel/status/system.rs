//! System-wide memory and CPU (Node's `systemStats.js`) and what `GET /api/platform` says about the operating system (Node's
//! `platform/index.js` and the two implementations' feature tables).

use std::sync::Mutex;

use serde_json::{json, Map, Value};

/// A number as JavaScript writes it: a whole number without a fraction, anything else as it is.
pub fn num(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// Memory and CPU of the whole machine. The CPU figure is the use since the previous call, so the sampler is kept between calls.
pub fn system_stats(slot: &Mutex<Option<sysinfo::System>>, now_ms: i64) -> Value {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = sysinfo::System::new().ok();
    }
    let Some(sys) = guard.as_mut() else {
        return json!({
            "totalMemMB": 0, "usedMemMB": 0, "usedMemPercent": 0, "cpuPercent": 0, "timestamp": now_ms,
        });
    };
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let mb = 1_048_576.0;
    let total_mb = (sys.total_memory() as f64 / mb).round();
    let free_mb = (sys.available_memory() as f64 / mb).round();
    let used_mb = total_mb - free_mb;
    let percent = ((used_mb / total_mb) * 1000.0).round() / 10.0;
    let cpu = f64::from(sys.global_cpu_usage()).round().clamp(0.0, 100.0);
    json!({
        "totalMemMB": num(total_mb),
        "usedMemMB": num(used_mb),
        "usedMemPercent": num(percent),
        "cpuPercent": num(cpu),
        "timestamp": now_ms,
    })
}

/// What `GET /api/platform` reports: the platform's id and what it can do. `GHP_PLATFORM` names another one for tests, as in Node.
pub fn platform() -> Value {
    let name = std::env::var("GHP_PLATFORM")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "win32".to_string()
            } else {
                "linux".to_string()
            }
        });
    platform_for(&name)
}

/// The description for a Node platform name: `win32` is Windows, anything else gets the Linux one (as Node's `forPlatform` does).
pub fn platform_for(name: &str) -> Value {
    let windows = name == "win32";
    let table: [(&str, bool); 6] = if windows {
        [
            ("windowControl", true),
            ("firewallRules", true),
            ("tray", true),
            ("selfUpdate", true),
            ("dataDirLockdown", true),
            ("systemd", false),
        ]
    } else {
        [
            ("windowControl", false),
            ("firewallRules", false),
            ("tray", false),
            ("selfUpdate", false),
            ("dataDirLockdown", true),
            ("systemd", true),
        ]
    };
    let mut features = Map::new();
    for (feature, on) in table {
        features.insert(feature.to_string(), json!(on));
    }
    json!({
        "id": if windows { "windows" } else { "linux" },
        "features": features,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn whole_numbers_are_written_without_a_fraction() {
        assert_eq!(num(42.0).to_string(), "42");
        assert_eq!(num(52.3).to_string(), "52.3");
        assert_eq!(num(f64::NAN), Value::Null);
    }

    #[test]
    fn windows_and_linux_have_their_own_features() {
        let win = platform_for("win32");
        assert_eq!(win["id"], "windows");
        assert_eq!(win["features"]["firewallRules"], true);
        assert_eq!(win["features"]["systemd"], false);
        let linux = platform_for("darwin");
        assert_eq!(linux["id"], "linux");
        assert_eq!(linux["features"]["systemd"], true);
        assert_eq!(linux["features"]["tray"], false);
        let keys: Vec<&String> = win["features"].as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "windowControl",
                "firewallRules",
                "tray",
                "selfUpdate",
                "dataDirLockdown",
                "systemd"
            ]
        );
    }

    #[test]
    fn the_system_figures_have_the_keys_the_panel_reads() {
        let slot = Mutex::new(None);
        let stats = system_stats(&slot, 1234);
        for key in [
            "totalMemMB",
            "usedMemMB",
            "usedMemPercent",
            "cpuPercent",
            "timestamp",
        ] {
            assert!(stats.get(key).is_some(), "{key}");
        }
        assert_eq!(stats["timestamp"], 1234);
    }
}
