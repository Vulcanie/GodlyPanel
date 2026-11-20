//! The status the panel serves for one server: the fields the panel keeps on the server entry (join address, session, password,
//! tags) over what the daemon's poller found (Node's `seedStatus`, `mergeRustStatus` and the change test of `diffAndBroadcast`).

use gp_process::poll::Status;
use serde_json::{json, Map, Value};

use crate::routes::{js_string, truthy};

/// A whole number, as JavaScript's `Number.isInteger` sees it.
pub fn whole(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    let f = v.as_f64()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15).then_some(f as i64)
}

/// Sets `key` in an ordered list of fields. A field that is already there keeps its place, as a JavaScript object does.
fn put(
    fields: &mut [(&str, Option<Value>)],
    extra: &mut Vec<(String, Value)>,
    key: &str,
    value: Option<Value>,
) {
    if let Some(field) = fields.iter_mut().find(|(k, _)| *k == key) {
        field.1 = value;
    } else if let Some(v) = value {
        extra.push((key.to_string(), v));
    }
}

/// One server's status: the entry's fields, then the poller's (without its own bookkeeping, and without nulls), then the two fields
/// the entry decides. `public` is the public address; with it and a game port, the join address is built from them.
pub fn merge(
    server: &Value,
    polled: Option<&Status>,
    public: &str,
    script_port: Option<u16>,
) -> Map<String, Value> {
    let stored = |key: &str| server.get(key).cloned();

    let known: Map<String, Value> = polled
        .and_then(|s| serde_json::to_value(s).ok())
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|(k, v)| k != "lastChecked" && k != "error" && !v.is_null())
        .collect();

    // The entry's port when it has one, then the start script's, then the port the daemon knows.
    let port = whole(server.get("port"))
        .map(|p| json!(p))
        .or_else(|| script_port.map(|p| json!(p)))
        .or_else(|| polled.and_then(|s| s.port).map(|p| json!(p)));

    let join = match (public.is_empty(), port.as_ref().and_then(Value::as_i64)) {
        (false, Some(p)) => Some(json!(format!("{public}:{p}"))),
        _ => stored("joinAddress"),
    };

    // Node's `sessionFor`: the label set on the server's page, else the address, else the name the game was given.
    let label = js_string(server.get("sessionLabel")).trim().to_string();
    let session = if !label.is_empty() {
        Some(json!(label))
    } else if truthy(join.as_ref()) {
        join.clone()
    } else {
        stored("sessionName")
    };

    let mut fields: Vec<(&str, Option<Value>)> = vec![
        ("sessionName", stored("sessionName")),
        ("serverPassword", stored("serverPassword")),
        ("joinAddress", join),
        ("session", session),
        ("sessionLabel", stored("sessionLabel")),
        ("port", port.clone()),
        (
            "tags",
            Some(
                stored("tags")
                    .filter(|v| !v.is_null())
                    .unwrap_or_else(|| json!([])),
            ),
        ),
        ("type", stored("type")),
        ("online", Some(json!(false))),
        ("playerCount", Some(json!(0))),
        ("playerList", Some(json!([]))),
    ];
    let mut extra: Vec<(String, Value)> = Vec::new();
    for (key, value) in &known {
        put(&mut fields, &mut extra, key, Some(value.clone()));
    }

    // The entry's session name wins when it has one; the port is the one worked out above, even when that is none.
    let seed_name = stored("sessionName");
    let session_name = if truthy(seed_name.as_ref()) {
        seed_name
    } else {
        known.get("sessionName").cloned()
    };
    put(&mut fields, &mut extra, "sessionName", session_name);
    put(&mut fields, &mut extra, "port", port);

    let mut out = Map::new();
    for (key, value) in fields {
        if let Some(v) = value {
            out.insert(key.to_string(), v);
        }
    }
    for (key, value) in extra {
        out.insert(key, value);
    }
    out
}

/// Whether a server's status moved in a way the panel announces (Node's test in `diffAndBroadcast`).
pub fn changed(cur: &Map<String, Value>, prev: &Map<String, Value>) -> bool {
    [
        "online",
        "playerCount",
        "sessionName",
        "joinAddress",
        "session",
    ]
    .iter()
    .any(|key| cur.get(*key) != prev.get(*key))
        || !same_players(cur.get("playerList"), prev.get("playerList"))
}

fn same_players(a: Option<&Value>, b: Option<&Value>) -> bool {
    let a: &[Value] = match a.and_then(Value::as_array) {
        Some(list) => list.as_slice(),
        None => &[],
    };
    let b: &[Value] = match b.and_then(Value::as_array) {
        Some(list) => list.as_slice(),
        None => &[],
    };
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn run(server: &Value, polled: Option<&Status>, public: &str) -> Map<String, Value> {
        merge(server, polled, public, None)
    }

    fn kind(kind: &str) -> Status {
        Status {
            kind: kind.into(),
            ..Status::default()
        }
    }

    #[test]
    fn an_unchecked_server_has_the_golden_fields_in_the_golden_order() {
        let server = json!({ "name": "Golden Minecraft", "type": "minecraft" });
        let text = serde_json::to_string(&run(&server, Some(&kind("minecraft")), "")).unwrap();
        assert_eq!(
            text,
            r#"{"tags":[],"type":"minecraft","online":false,"playerCount":0,"playerList":[]}"#
        );
    }

    #[test]
    fn the_join_address_is_the_public_address_and_the_game_port() {
        let server =
            json!({ "name": "A", "type": "minecraft", "port": 25565, "joinAddress": "old:1" });
        let map = run(&server, Some(&kind("minecraft")), "203.0.113.9");
        assert_eq!(map["joinAddress"], "203.0.113.9:25565");
        assert_eq!(map["session"], "203.0.113.9:25565");
        assert_eq!(map["port"], 25565);
    }

    #[test]
    fn without_a_public_address_the_stored_join_address_stands() {
        let server = json!({ "name": "A", "joinAddress": "play.example.com:7777" });
        let map = run(&server, None, "");
        assert_eq!(map["joinAddress"], "play.example.com:7777");
        assert_eq!(map["session"], "play.example.com:7777");
    }

    #[test]
    fn a_session_label_wins_over_the_address_and_is_trimmed() {
        let server = json!({ "name": "A", "sessionLabel": "  Heroes  ", "port": 7777 });
        let map = run(&server, None, "203.0.113.9");
        assert_eq!(map["session"], "Heroes");
        assert_eq!(map["sessionLabel"], "  Heroes  ");
    }

    #[test]
    fn the_poller_fills_in_what_it_found_and_not_its_bookkeeping() {
        let server = json!({ "name": "A", "sessionName": "" });
        let polled = Status {
            kind: "valheim".into(),
            online: true,
            player_count: 2,
            player_list: vec!["ann".into()],
            max_players: Some(10),
            ping: Some(12),
            session_name: Some("Game".into()),
            error: Some("old".into()),
            last_checked: 5,
            ..Status::default()
        };
        let map = run(&server, Some(&polled), "");
        assert_eq!(
            map["sessionName"], "Game",
            "an empty stored name gives way to the game's own"
        );
        assert_eq!(map["maxplayers"], 10);
        assert_eq!(map["ping"], 12);
        assert_eq!(map["online"], true);
        assert!(!map.contains_key("error"));
        assert!(!map.contains_key("lastChecked"));
    }

    #[test]
    fn the_port_falls_back_to_the_daemon_when_the_entry_has_none() {
        let polled = Status {
            kind: "ark".into(),
            port: Some(7777),
            ..Status::default()
        };
        let map = run(&json!({ "name": "A" }), Some(&polled), "");
        assert_eq!(map["port"], 7777);
    }

    #[test]
    fn a_change_is_a_different_online_flag_count_name_or_player_list() {
        let base = run(&json!({ "name": "A" }), Some(&kind("x")), "");
        assert!(!changed(&base, &base));
        let mut more = base.clone();
        more.insert("playerList".into(), json!(["a", "b"]));
        assert!(changed(&more, &base));
        let mut swapped = base.clone();
        swapped.insert("playerList".into(), json!(["a"]));
        let mut other = base.clone();
        other.insert("playerList".into(), json!(["b"]));
        assert!(changed(&swapped, &other), "one leaves as another joins");
        let mut online = base.clone();
        online.insert("online".into(), json!(true));
        assert!(changed(&online, &base));
    }

    #[test]
    fn whole_accepts_only_integers() {
        assert_eq!(whole(Some(&json!(25565))), Some(25565));
        assert_eq!(whole(Some(&json!(25565.0))), Some(25565));
        assert_eq!(whole(Some(&json!(1.5))), None);
        assert_eq!(whole(Some(&json!("25565"))), None);
        assert_eq!(whole(None), None);
    }
}
